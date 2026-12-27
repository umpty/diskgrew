//! Writes a result for people.

use std::fmt::Write as _;
use std::io::{self, Write};

use crate::compare::{History, Moved};
use crate::place::Place;
use crate::rows::{Row, Rows};
use crate::scan::{Problem, Reason};
use crate::system::{AllDeleted, Space};
use crate::text::{count, escape, size};
use crate::tree::{LARGE, Moment, Sum};
use crate::when::{local, local_exact};

/// How many paths a line names before it counts the rest.
const NAMED: usize = 3;

/// The answer when it comes from the times of the files.
pub(crate) struct Estimate {
    pub(crate) new: Rows,
    pub(crate) changed: Rows,
    /// Files whose times only tell of a new name, owner or permissions.
    pub(crate) unclear: Rows,
    /// Files with a time that has yet to come.
    pub(crate) ahead: Sum,
    /// Whether files that are new can be told from files that changed.
    pub(crate) has_births: bool,
    /// The one that is closest to the moment that is asked about.
    pub(crate) snapshot: Option<Moment>,
}

/// The answer when there is a snapshot.
pub(crate) struct Exact {
    /// The space of then.
    pub(crate) then: Space,
    pub(crate) grew: ExactRows,
    pub(crate) shrank: ExactRows,
    pub(crate) moved: Vec<Moved>,
    /// How many of the moved ones are named.
    pub(crate) named: usize,
    /// Directories that could be read only then or only now.
    pub(crate) unknown: Vec<Vec<u8>>,
    /// Directories that something was mounted on in one of the two runs.
    pub(crate) mounted: Vec<Vec<u8>>,
    /// Whether one of those had something in it in the other.
    pub(crate) hides: bool,
}

pub(crate) struct ExactRows {
    pub(crate) rows: Rows,
    /// For each row that is shown.
    pub(crate) past: Vec<History>,
}

/// What a whole disk uses, and what is known about it.
pub(crate) struct Account {
    pub(crate) used: u64,
    pub(crate) files: u64,
    pub(crate) deleted: AllDeleted,
    pub(crate) then: Option<Then>,
}

pub(crate) struct Then {
    pub(crate) used: u64,
    pub(crate) files: u64,
    pub(crate) deleted: Option<u64>,
}

impl Account {
    /// What is used and in no file that was seen. Less than nothing when files
    /// share what they take.
    pub(crate) fn rest(&self) -> i64 {
        difference(self.used, self.files.saturating_add(self.deleted.bytes()))
    }

    pub(crate) fn rest_then(&self) -> Option<i64> {
        let then = self.then.as_ref()?;
        Some(difference(
            then.used,
            then.files.saturating_add(then.deleted.unwrap_or(0)),
        ))
    }
}

fn difference(one: u64, other: u64) -> i64 {
    let size = i64::try_from(one.abs_diff(other)).unwrap_or(i64::MAX);
    if one < other { -size } else { size }
}

pub(crate) enum Answer {
    Estimate(Estimate),
    Exact(Exact),
}

pub(crate) struct Report<'a> {
    pub(crate) place: &'a Place,
    pub(crate) space: Space,
    pub(crate) now: Moment,
    /// The moment that is compared with.
    pub(crate) since: Moment,
    pub(crate) answer: Answer,
    /// Only for a whole disk.
    pub(crate) account: Option<Account>,
    /// How much of the large new and changed files other files share.
    pub(crate) shared: u64,
    pub(crate) problems: &'a [Problem],
    /// Places below the path where another disk is mounted.
    pub(crate) others: Vec<&'a [u8]>,
    /// Full paths of other volumes of this disk, and of second mounts of it.
    pub(crate) same_disk: Vec<Vec<u8>>,
}

impl Report<'_> {
    /// Whether everything that was asked for was seen.
    pub(crate) fn is_complete(&self) -> bool {
        self.problems.is_empty()
            && self.unknown().is_empty()
            && !matches!(&self.answer, Answer::Exact(exact) if exact.hides)
    }

    /// Whether the path holds all files of its disk.
    pub(crate) fn is_whole(&self) -> bool {
        self.place.disk.is_whole() && self.same_disk.is_empty()
    }

    fn unknown(&self) -> &[Vec<u8>] {
        match &self.answer {
            Answer::Exact(exact) => &exact.unknown,
            Answer::Estimate(_) => &[],
        }
    }

    pub(crate) fn text(&self, out: &mut impl Write) -> io::Result<()> {
        let Space {
            size: whole, free, ..
        } = self.space;
        let path = escape(self.place.path());
        write!(out, "{path}  {} free of {}", size(free), size(whole))?;
        match &self.answer {
            Answer::Estimate(estimate) => self.estimate(out, estimate)?,
            Answer::Exact(exact) => self.exact(out, exact)?,
        }
        if self.shared >= LARGE {
            writeln!(
                out,
                "\nOf the new and changed files, {} is shared with other files and may take nothing",
                size(self.shared)
            )?;
        }
        if self.place.disk.hides_compression() {
            writeln!(
                out,
                "\nThis disk compresses files, and tells their sizes from before that"
            )?;
        }
        if let Some(account) = &self.account {
            self.account(out, account)?;
        }
        if let Some(line) = self.unreadable() {
            writeln!(out, "\n{line}")?;
        }
        if let Some(line) = self.uncompared() {
            writeln!(out, "\n{line}")?;
        }
        if let Some(line) = self.mounted() {
            writeln!(out, "\n{line}")?;
        }
        if !self.same_disk.is_empty() {
            let places: Vec<&[u8]> = self.same_disk.iter().map(|path| &path[..]).collect();
            let places = named(&places, <[u8]>::to_vec);
            writeln!(out, "\nOther places on this disk, not counted: {places}")?;
        }
        if !self.others.is_empty() {
            writeln!(
                out,
                "\nOther disks, not counted: {}",
                self.names(&self.others)
            )?;
        }
        Ok(())
    }

    fn estimate(&self, out: &mut impl Write, estimate: &Estimate) -> io::Result<()> {
        let Estimate {
            new,
            changed,
            unclear,
            ahead,
            has_births,
            snapshot,
        } = estimate;
        let unknown = if self.place.disk.is_whole() {
            "counts as new, and what was deleted is not known."
        } else {
            "counts as new. What was deleted, or moved here from elsewhere on the disk, is not\n\
             known."
        };
        writeln!(
            out,
            "\nSince {}, estimated from the times of the files. A file that was replaced\n{unknown}",
            local(self.since)
        )?;
        if let Some(snapshot) = snapshot {
            let moment = local_exact(*snapshot);
            writeln!(
                out,
                "There is a snapshot to compare with: --since \"{moment}\""
            )?;
        }
        if *has_births || new.total.bytes > 0 {
            writeln!(out, "\nNew files, {}", size(new.total.bytes))?;
            self.estimated_rows(out, new, "+")?;
        }
        let title = if *has_births {
            "Changed files"
        } else {
            "New or changed files"
        };
        writeln!(
            out,
            "\n{title}, grew by at most {}",
            size(changed.total.bytes)
        )?;
        self.estimated_rows(out, changed, "")?;
        if unclear.total.files > 0 {
            writeln!(
                out,
                "\nChanged, or only renamed or given other permissions, grew by at most {}",
                size(unclear.total.bytes)
            )?;
            self.estimated_rows(out, unclear, "")?;
        }
        if ahead.files > 0 {
            writeln!(
                out,
                "\nThe clock was wrong: {} in {} has a time that is yet to come",
                size(ahead.bytes),
                count(ahead.files, "file", "files")
            )?;
        }
        Ok(())
    }

    fn estimated_rows(&self, out: &mut impl Write, rows: &Rows, sign: &str) -> io::Result<()> {
        let files = |sum: Sum| match sum.files {
            0 => String::new(),
            files => count(files, "file", "files"),
        };
        let mut lines = Vec::new();
        for row in &rows.shown {
            lines.push([size(row.sum.bytes), files(row.sum), self.name(row)]);
        }
        if rows.elsewhere.bytes > 0 {
            let elsewhere = rows.elsewhere;
            lines.push([
                size(elsewhere.bytes),
                files(elsewhere),
                ELSEWHERE.to_owned(),
            ]);
        }
        table(out, sign, &lines)
    }

    fn exact(&self, out: &mut impl Write, exact: &Exact) -> io::Result<()> {
        let (then, now) = (exact.then.free, self.space.free);
        let difference = size(then.abs_diff(now));
        let since = local(self.since);
        match then.cmp(&now) {
            std::cmp::Ordering::Less => writeln!(out, ", {difference} more than then")?,
            std::cmp::Ordering::Equal => writeln!(out, ", the same as then")?,
            std::cmp::Ordering::Greater => writeln!(out, ", {difference} less than then")?,
        }
        writeln!(
            out,
            "Since {since}, compared with the snapshot of that moment."
        )?;
        for (title, sign, ExactRows { rows, past }) in
            [("Grew", "+", &exact.grew), ("Shrank", "-", &exact.shrank)]
        {
            writeln!(out, "\n{title}, {}", size(rows.total.bytes))?;
            let mut lines = Vec::new();
            for (row, past) in rows.shown.iter().zip(past) {
                // A directory can shrink here and grow more there. What it took and
                // takes would then contradict the row.
                let is_opposite = match past {
                    History::Changed(change) if sign == "+" => change.now < change.then,
                    History::Changed(change) => change.now > change.then,
                    _ => false,
                };
                let past = if row.is_rest || is_opposite {
                    String::new()
                } else {
                    self.history(*past)
                };
                lines.push([size(row.sum.bytes), past, self.name(row)]);
            }
            if rows.elsewhere.bytes > 0 {
                lines.push([
                    size(rows.elsewhere.bytes),
                    String::new(),
                    ELSEWHERE.to_owned(),
                ]);
            }
            table(out, sign, &lines)?;
        }
        self.moved(out, exact)
    }

    fn moved(&self, out: &mut impl Write, exact: &Exact) -> io::Result<()> {
        let large = exact.moved.iter().filter(|moved| moved.bytes >= LARGE);
        let lines: Vec<_> = large
            .take(exact.named)
            .map(|moved| {
                let [from, to] =
                    [&moved.from, &moved.to].map(|path| escape(&self.place.full(path)));
                // A name can hold any sign that would part the two.
                [
                    [size(moved.bytes), from],
                    [String::new(), format!("to {to}")],
                ]
            })
            .collect();
        if lines.is_empty() {
            return Ok(());
        }
        writeln!(out, "\nMoved, and not counted")?;
        table(out, "", lines.as_flattened())?;
        match exact.moved.len() - lines.len() {
            0 => Ok(()),
            more => writeln!(
                out,
                "  and {} that take less",
                count(more as u64, "other", "others")
            ),
        }
    }

    fn account(&self, out: &mut impl Write, account: &Account) -> io::Result<()> {
        let Account {
            used,
            files,
            deleted,
            then,
        } = account;
        if !deleted.files.is_empty() {
            writeln!(
                out,
                "\nDeleted, and still in use by a program, {}",
                size(deleted.bytes())
            )?;
            let mut lines: Vec<_> = deleted
                .files
                .iter()
                .take(NAMED)
                .map(|file| {
                    let program = escape(&file.program);
                    [
                        size(file.bytes),
                        format!("{program}, process {}", file.process),
                    ]
                })
                .collect();
            let others = &deleted.files[lines.len()..];
            if !others.is_empty() {
                let bytes = others.iter().map(|file| file.bytes).sum();
                let number = count(others.len() as u64, "other file", "other files");
                lines.push([size(bytes), number]);
            }
            table(out, "", &lines)?;
        }
        if !deleted.unknown.is_empty() {
            let files: Vec<&[u8]> = deleted.unknown.iter().map(|path| &path[..]).collect();
            let files = named(&files, <[u8]>::to_vec);
            writeln!(
                out,
                "\nDeleted, and held by a loop device, on this disk or another, of unknown size: {files}"
            )?;
        }
        let change = |now: i64, then: Option<i64>| {
            then.map_or(String::new(), |then| signed(now.saturating_sub(then), "+"))
        };
        let whole = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
        let then_whole = |part: fn(&Then) -> u64| then.as_ref().map(|then| whole(part(then)));
        let rest = account.rest();
        let used_change = match then_whole(|then| then.used) {
            Some(then) => format!(", {}", change(whole(*used), Some(then))),
            None => String::new(),
        };
        writeln!(out, "\nUsed, {}{used_change}", size(*used))?;
        let asked = if deleted.is_complete {
            ""
        } else {
            ", as far as you may see"
        };
        let what = if rest < 0 {
            "because files are compressed or share what they take"
        } else if self.is_whole() {
            "in no file: snapshots, the file system itself, or not readable"
        } else {
            "in no file that was seen: other places on this disk, snapshots, or not readable"
        };
        let gone = deleted.known();
        let gone_then = then.as_ref().and_then(|then| then.deleted);
        // A change needs both sides.
        let gone_change = match (gone, gone_then) {
            (Some(now), Some(then)) => change(whole(now), Some(whole(then))),
            _ => String::new(),
        };
        let lines = [
            [
                size(*files),
                change(whole(*files), then_whole(|then| then.files)),
                "in files".to_owned(),
            ],
            match gone {
                Some(gone) => [
                    size(gone),
                    gone_change,
                    format!("in deleted files that are in use{asked}"),
                ],
                None => [
                    "?".to_owned(),
                    gone_change,
                    "in deleted files that are in use: not asked while a network share is mounted"
                        .to_owned(),
                ],
            },
            [
                signed(rest, ""),
                change(rest, account.rest_then()),
                what.to_owned(),
            ],
        ];
        if then.is_some() {
            table(out, "", &lines)
        } else {
            table(out, "", &lines.map(|[size, _, what]| [size, what]))
        }
    }

    fn history(&self, history: History) -> String {
        match history {
            History::New(_) => "new".to_owned(),
            History::Gone(_) => "gone".to_owned(),
            History::Changed(change) => format!("{} -> {}", size(change.then), size(change.now)),
            History::WasSmall(now) if self.place.disk.is_whole() => {
                format!("under {} -> {}", size(LARGE), size(now))
            }
            // Only what is below the path is known.
            History::WasSmall(now) => {
                format!("elsewhere or under {} -> {}", size(LARGE), size(now))
            }
            History::IsSmall(then) => format!("{} -> under {}", size(then), size(LARGE)),
        }
    }

    fn name(&self, row: &Row) -> String {
        let mut name = escape(&self.place.full(&row.path));
        if row.is_rest {
            name.push_str("  (the rest of it)");
        }
        name
    }

    /// What was not seen, for when nothing else is written.
    pub(crate) fn gaps_in_one_line(&self) -> String {
        let lines = [self.unreadable(), self.uncompared(), self.mounted()];
        lines.into_iter().flatten().collect::<Vec<_>>().join(". ")
    }

    fn unreadable(&self) -> Option<String> {
        let paths: Vec<&[u8]> = self
            .problems
            .iter()
            .map(|problem| &problem.path[..])
            .collect();
        self.about(&paths, |number| format!("Could not read {number}"))
    }

    fn uncompared(&self) -> Option<String> {
        let paths: Vec<&[u8]> = self.unknown().iter().map(|path| &path[..]).collect();
        self.about(&paths, |number| {
            format!("Could not compare {number} that only one of the two runs could read")
        })
    }

    fn mounted(&self) -> Option<String> {
        let Answer::Exact(Exact { mounted, .. }) = &self.answer else {
            return None;
        };
        let paths: Vec<&[u8]> = mounted.iter().map(|path| &path[..]).collect();
        self.about(&paths, |number| {
            format!("Could not compare {number} with a mount in only one of the two runs")
        })
    }

    fn about(&self, paths: &[&[u8]], what: impl Fn(String) -> String) -> Option<String> {
        let number = count(paths.len() as u64, "directory", "directories");
        (!paths.is_empty()).then(|| format!("{}: {}", what(number), self.names(paths)))
    }

    fn names(&self, paths: &[&[u8]]) -> String {
        named(paths, |path| self.place.full(path))
    }
}

/// The first few paths, and how many more there are.
fn named(paths: &[&[u8]], full: impl Fn(&[u8]) -> Vec<u8>) -> String {
    let names = paths.iter().take(NAMED).map(|path| escape(&full(path)));
    let mut text = names.collect::<Vec<_>>().join(", ");
    if paths.len() > NAMED {
        let _ = write!(text, " and {} more", paths.len() - NAMED);
    }
    text
}

fn signed(bytes: i64, plus: &str) -> String {
    let sign = if bytes < 0 { "-" } else { plus };
    format!("{sign}{}", size(bytes.unsigned_abs()))
}

const ELSEWHERE: &str = "in other places";

/// Writes lines with every column to the right, and the last one to the left.
pub(crate) fn table<const COLUMNS: usize>(
    out: &mut impl Write,
    sign: &str,
    lines: &[[String; COLUMNS]],
) -> io::Result<()> {
    let width = |column: usize| {
        lines
            .iter()
            .map(|line| line[column].len())
            .max()
            .unwrap_or(0)
    };
    for line in lines {
        write!(out, " ")?;
        for (column, cell) in line.iter().enumerate() {
            let cell = if column == 0 {
                format!("{sign}{cell}")
            } else {
                cell.clone()
            };
            if column + 1 == COLUMNS {
                writeln!(out, " {cell}")?;
            } else {
                let width = width(column) + if column == 0 { sign.len() } else { 0 };
                write!(out, " {cell:>width$} ")?;
            }
        }
    }
    Ok(())
}

/// Why a directory could not be read.
pub(crate) fn reason(problem: &Problem) -> String {
    match problem.reason {
        Reason::System(error) => io::Error::from(error).to_string(),
        Reason::TooDeep => "too many directories in each other".to_owned(),
        Reason::TooMany => "too many directories".to_owned(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
