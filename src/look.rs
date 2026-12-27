//! Examines a disk: what was then, what is now, and what grew in between.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use crate::cli::{Failure, INCOMPLETE, KILLED_BY_SIGNAL, Look, complain};
use crate::compare::{Comparison, Direction, Past, compare};
use crate::estimate::{Age, Recent};
use crate::json;
use crate::place::Place;
use crate::progress::Progress;
use crate::report::{self, Account, Answer, Estimate, Exact, ExactRows, Report, Then};
use crate::rows::{self, Limits, Rows, choose};
use crate::scan::{Scan, scan};
use crate::snapshot::{self, Header};
use crate::store::{Saved, Store, closest, nearest};
use crate::system;
use crate::text::{escape, size};
use crate::tree::{Moment, ROOT, Sum, Tree};
use crate::when::{self, Since, local};

/// More threads than this slow each other down in the kernel.
const MOST_THREADS: usize = 8;

pub(crate) fn look(look: &Look) -> Result<ExitCode, Failure> {
    let path = escape(look.path.as_os_str().as_bytes());
    let cannot_read = |error: io::Error| {
        complain(&format!("cannot read {path}: {error}"));
        Failure::Told
    };
    let place = Place::find(&look.path).map_err(cannot_read)?;
    let now = when::now();
    let store = Store::of_user();
    let snapshots = snapshots(store.as_ref(), &place);
    let (since, past) = past(look.since, now, &snapshots, &place)?;

    let progress = Progress::start(!look.quiet);
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    let threads = processors.min(MOST_THREADS);
    let scan = scan(&place.directory, &place.disk, since, threads, &progress);
    drop(progress);
    let scan = scan.map_err(cannot_read)?;
    if let [problem, ..] = &scan.problems[..]
        && problem.path.is_empty()
        && scan.tree.directories.len() == 1
    {
        complain(&format!("cannot read {path}: {}", report::reason(problem)));
        return Err(Failure::Told);
    }
    for problem in scan.problems.iter().filter(|_| look.verbose) {
        let path = escape(&place.full(&problem.path));
        complain(&format!("cannot read {path}: {}", report::reason(problem)));
    }

    let space = place
        .disk
        .space(place.directory.as_fd())
        .map_err(|error| cannot_read(error.into()))?;
    // Only for a whole disk do its files and its numbers have to agree.
    let account = place.disk.is_whole().then(|| Account {
        used: space.used,
        files: scan.tree.total(),
        deleted: system::deleted(scan.device),
        then: past.as_ref().map(|(header, _)| Then {
            used: header.space.used,
            files: header.files,
            deleted: header.deleted,
        }),
    });
    let comparison = past.as_ref().map(|(_, tree)| compare(tree, &scan.tree));
    let answer = if let (Some(comparison), Some((header, _))) = (&comparison, &past) {
        Answer::Exact(exact(&place, comparison, header, &scan, look))
    } else {
        let closest = closest(&snapshots, since, now).map(|saved| saved.header.at);
        Answer::Estimate(estimate(&scan, closest, look))
    };
    let others = scan.others.iter().map(|path| &path[..]);
    let report = Report {
        place: &place,
        space,
        now,
        since,
        answer,
        account,
        shared: scan.shared,
        problems: &scan.problems,
        others: others
            .filter(|path| place.disk.is_worth_naming(path))
            .collect(),
    };
    let is_complete = report.is_complete();
    let written = if look.quiet {
        if !is_complete {
            complain(&report.gaps_in_one_line());
        }
        Ok(())
    } else {
        write(&report, look)
    };
    let deleted = report
        .account
        .as_ref()
        .map_or(0, |account| account.deleted.bytes());
    drop(report);
    drop(comparison);
    let header = Header {
        path: place.path().to_vec(),
        at: now,
        space,
        inode: scan.tree.directories[ROOT as usize].inode,
        birth: scan.tree.directories[ROOT as usize].birth,
        files: scan.tree.total(),
        deleted,
    };
    // Whoever reads the answer may have seen enough. The snapshot is for the
    // next run.
    let is_saved = look.no_save || save(store.as_ref(), &header, &scan.tree, look)?;
    written?;
    Ok(if is_complete && is_saved {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(INCOMPLETE)
    })
}

/// The snapshots of this path on this disk, the newest first.
fn snapshots(store: Option<&Store>, place: &Place) -> Vec<Saved> {
    let Some(store) = store else {
        return Vec::new();
    };
    match store.list(Some(place.path())) {
        Ok(listed) => {
            let mut snapshots = listed.snapshots;
            snapshots.retain(|saved| place.is_same(saved.header.inode, saved.header.birth));
            snapshots
        }
        Err(error) => {
            let directory = escape(store.directory().as_os_str().as_bytes());
            complain(&format!(
                "cannot read the snapshots in {directory}: {error}"
            ));
            Vec::new()
        }
    }
}

/// The moment to compare with, and the state of then when it was recorded.
fn past(
    since: Since,
    now: Moment,
    snapshots: &[Saved],
    place: &Place,
) -> Result<(Moment, Option<(Header, Tree)>), Failure> {
    let (asked, found) = match since {
        Since::At(moment) => (Some(moment), nearest(snapshots, moment, now)),
        Since::Last => (None, snapshots.iter().find(|saved| saved.header.at < now)),
    };
    let loaded = found.map(|saved| {
        let file = File::open(&saved.file).map_err(snapshot::Unusable::Unreadable);
        file.and_then(snapshot::read)
            .map_err(|error| (saved, error))
    });
    match (loaded, asked) {
        (Some(Ok(past)), _) => Ok((past.0.at, Some(past))),
        (Some(Err((saved, error))), asked) => {
            let file = escape(saved.file.as_os_str().as_bytes());
            complain(&format!("cannot use the snapshot {file}: {error}"));
            Ok((asked.ok_or(Failure::Told)?, None))
        }
        (None, Some(moment)) => Ok((moment, None)),
        (None, None) => {
            let path = escape(place.path());
            complain(&format!("there is no snapshot of {path} yet"));
            Err(Failure::Told)
        }
    }
}

fn write(report: &Report<'_>, look: &Look) -> io::Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());
    if look.json {
        json::report(report, &mut out)?;
    } else {
        report.text(&mut out)?;
    }
    out.flush()
}

/// Returns whether there is a new snapshot. A signal that comes while it is
/// written ends the program right after.
fn save(store: Option<&Store>, header: &Header, tree: &Tree, look: &Look) -> Result<bool, Failure> {
    let Some(store) = store else {
        complain(&"the snapshot was not saved: HOME is not set");
        return Ok(false);
    };
    let signal = Arc::new(AtomicUsize::new(0));
    for number in [SIGHUP, SIGINT, SIGTERM] {
        let value = usize::try_from(number).unwrap_or_default();
        signal_hook::flag::register_usize(number, Arc::clone(&signal), value)?;
    }
    let result = store.save(header, tree, look.keep.into());
    let signal = u8::try_from(signal.load(Ordering::Relaxed)).unwrap_or_default();
    if signal != 0 {
        return Err(Failure::Signal(KILLED_BY_SIGNAL + signal));
    }
    match result {
        Ok(bytes) => {
            if !look.quiet {
                complain(&format!("saved a snapshot of {}", size(bytes)));
            }
            Ok(true)
        }
        Err(error) => {
            complain(&format!("the snapshot was not saved: {error}"));
            Ok(false)
        }
    }
}

fn limits(look: &Look) -> Limits {
    Limits {
        rows: look.rows.into(),
        depth: look.depth.map_or(usize::MAX, usize::from),
    }
}

fn exact(
    place: &Place,
    comparison: &Comparison<'_>,
    then: &Header,
    scan: &Scan,
    look: &Look,
) -> Exact {
    let rows = |direction| {
        let rows = comparison.rows(direction, |directories, files| {
            choose(directories, files, limits(look))
        });
        let is_new = |file: usize| scan.ages[file] == Age::New;
        let past = rows
            .shown
            .iter()
            .map(|row| match comparison.past(row.what, is_new) {
                Past::Gone(then) if place.has_file(&row.path) => Past::IsSmall(then),
                past => past,
            });
        ExactRows {
            past: past.collect(),
            rows,
        }
    };
    Exact {
        then: then.space,
        grew: rows(Direction::Grew),
        shrank: rows(Direction::Shrank),
        moved: comparison.moved.clone(),
        named: look.rows.into(),
        unknown: comparison.unknown.clone(),
    }
}

fn estimate(scan: &Scan, snapshot: Option<Moment>, look: &Look) -> Estimate {
    let rows = |age: Age, part: fn(&Recent) -> Sum| -> Rows {
        let directories = scan.tree.directories.iter().zip(&scan.recent);
        let directories = directories.map(|(directory, recent)| rows::Place {
            parent: directory.parent,
            name: &directory.name,
            sum: part(recent),
        });
        let files = scan.tree.files.iter().zip(&scan.ages);
        let files = files
            .filter(|&(_, &is)| is == age)
            .map(|(file, _)| rows::Place {
                parent: file.directory,
                name: &file.name,
                sum: Sum::file(file.bytes),
            });
        choose(
            &directories.collect::<Vec<_>>(),
            &files.collect::<Vec<_>>(),
            limits(look),
        )
    };
    Estimate {
        new: rows(Age::New, |recent| recent.new),
        changed: rows(Age::Changed, |recent| recent.changed),
        renamed: scan.renamed,
        has_births: scan.has_births,
        snapshot,
    }
}

/// Writes the snapshots that there are.
pub(crate) fn list(is_json: bool) -> Result<ExitCode, Failure> {
    let listed = match Store::of_user() {
        Some(store) => store.list(None).map_err(|error| {
            let directory = escape(store.directory().as_os_str().as_bytes());
            complain(&format!(
                "cannot read the snapshots in {directory}: {error}"
            ));
            Failure::Told
        })?,
        None => crate::store::Listed::default(),
    };
    let mut out = BufWriter::new(io::stdout().lock());
    if is_json {
        json::snapshots(&listed.snapshots, &mut out)?;
    } else {
        let mut lines = Vec::new();
        for saved in &listed.snapshots {
            let Header {
                path, at, files, ..
            } = &saved.header;
            lines.push([
                local(*at),
                format!("{} in files", size(*files)),
                format!("{} on disk", size(saved.bytes)),
                escape(path),
            ]);
        }
        report::table(&mut out, "", &lines)?;
    }
    out.flush()?;
    for (file, error) in &listed.unusable {
        let file = escape(file.as_os_str().as_bytes());
        complain(&format!("cannot use the snapshot {file}: {error}"));
    }
    if listed.snapshots.is_empty() && !is_json {
        complain(&"there are no snapshots yet");
    }
    Ok(if listed.unusable.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(INCOMPLETE)
    })
}
