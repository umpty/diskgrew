//! Writes a result for people.

use std::fmt::Write as _;
use std::io::{self, Write};

use jiff::tz::TimeZone;

use crate::place::Place;
use crate::rows::Rows;
use crate::scan::{Problem, Reason};
use crate::system::Space;
use crate::text::{count, escape, size};
use crate::tree::{Moment, Sum};
use crate::when::local;

/// How many paths a line names before it counts the rest.
const NAMED: usize = 3;

/// The answer when it comes from the times of the files.
pub(crate) struct Estimate {
    pub(crate) new: Rows,
    pub(crate) changed: Rows,
    pub(crate) renamed: Sum,
    /// Whether files that are new can be told from files that changed.
    pub(crate) has_births: bool,
}

pub(crate) struct Report<'a> {
    pub(crate) place: &'a Place,
    pub(crate) space: Space,
    pub(crate) now: Moment,
    /// The moment that is compared with.
    pub(crate) since: Moment,
    pub(crate) estimate: Estimate,
    pub(crate) problems: &'a [Problem],
    /// Places below the path where another disk is mounted.
    pub(crate) others: Vec<&'a [u8]>,
}

impl Report<'_> {
    pub(crate) fn text(&self, out: &mut impl Write) -> io::Result<()> {
        let Space {
            size: whole, free, ..
        } = self.space;
        let path = escape(self.place.path());
        writeln!(out, "{path}  {} free of {}", size(free), size(whole))?;
        let Estimate {
            new,
            changed,
            renamed,
            has_births,
        } = &self.estimate;
        writeln!(
            out,
            "Since {}, estimated from the times of the files. A file that was replaced\n\
             counts as new, and what was deleted is not known.",
            local(self.since, &TimeZone::system())
        )?;
        if *has_births || new.total.bytes > 0 {
            writeln!(out, "\nNew files, {}", size(new.total.bytes))?;
            self.rows(out, new, "+")?;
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
        self.rows(out, changed, "")?;
        if renamed.files > 0 {
            writeln!(
                out,
                "\nNot counted: {} in {} with a new name, owner or permissions only",
                size(renamed.bytes),
                count(renamed.files, "file", "files")
            )?;
        }
        self.gaps(out)
    }

    fn rows(&self, out: &mut impl Write, rows: &Rows, sign: &str) -> io::Result<()> {
        let line = |sum: Sum, place: &str| {
            let files = match sum.files {
                0 => String::new(),
                files => count(files, "file", "files"),
            };
            [
                format!("{sign}{}", size(sum.bytes)),
                files,
                place.to_owned(),
            ]
        };
        let mut lines: Vec<[String; 3]> = Vec::new();
        for row in &rows.shown {
            let mut place = escape(&self.place.full(&row.path));
            if row.is_rest {
                place.push_str("  (the rest of it)");
            }
            lines.push(line(row.sum, &place));
        }
        if rows.elsewhere.bytes > 0 {
            lines.push(line(rows.elsewhere, "in other places"));
        }
        table(out, &lines)
    }

    /// Names what was not looked at.
    fn gaps(&self, out: &mut impl Write) -> io::Result<()> {
        if !self.problems.is_empty() {
            let paths: Vec<&[u8]> = self
                .problems
                .iter()
                .map(|problem| &problem.path[..])
                .collect();
            let directories = count(paths.len() as u64, "directory", "directories");
            writeln!(
                out,
                "\nCould not read {directories}: {}",
                self.named(&paths)
            )?;
        }
        if !self.others.is_empty() {
            writeln!(
                out,
                "\nOther disks, not counted: {}",
                self.named(&self.others)
            )?;
        }
        Ok(())
    }

    fn named(&self, paths: &[&[u8]]) -> String {
        let names = paths
            .iter()
            .take(NAMED)
            .map(|path| escape(&self.place.full(path)));
        let mut text = names.collect::<Vec<_>>().join(", ");
        if paths.len() > NAMED {
            let _ = write!(text, " and {} more", paths.len() - NAMED);
        }
        text
    }
}

/// Writes lines with the first two columns to the right and the last to the
/// left.
fn table(out: &mut impl Write, lines: &[[String; 3]]) -> io::Result<()> {
    let width = |column: usize| {
        lines
            .iter()
            .map(|line| line[column].len())
            .max()
            .unwrap_or(0)
    };
    let (first, second) = (width(0), width(1));
    for [one, two, three] in lines {
        writeln!(out, "  {one:>first$}  {two:>second$}  {three}")?;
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
