//! Examines a disk: what was then, what is now, and what grew in between.

use std::io::{self, BufWriter, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use crate::cli::{Failure, INCOMPLETE, KILLED_BY_SIGNAL, Look, complain};
use crate::compare::{Comparison, Direction, History, compare};
use crate::estimate::{Age, Recent};
use crate::json;
use crate::past::{Past, Snapshots, refuse};
use crate::place::Place;
use crate::progress::Progress;
use crate::report::{self, Account, Answer, Estimate, Exact, ExactRows, Report, Then};
use crate::rows::{self, Limits, Rows, choose};
use crate::scan::{Scan, scan};
use crate::snapshot::Header;
use crate::store::Store;
use crate::system::{Other, Space};
use crate::text::{escape, size};
use crate::tree::{Moment, ROOT, Sum, Tree};
use crate::when::{self, local};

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
    let snapshots = Snapshots::find(store.as_ref(), &place);
    let Past {
        since,
        state: past,
        is_what_was_asked,
    } = snapshots.load(look.since, now, &place)?;

    let progress = Progress::start(!look.quiet);
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    let threads = processors.min(MOST_THREADS);
    let scan = scan(
        &place.directory,
        &place.disk,
        since,
        now,
        threads,
        &progress,
    );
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
    let account = account(
        &place,
        &space,
        &scan,
        past.as_ref().map(|(header, _)| header),
    );
    let comparison = past.as_ref().map(|(_, tree)| compare(tree, &scan.tree));
    let answer = if let (Some(comparison), Some((header, _))) = (&comparison, &past) {
        Answer::Exact(exact(&place, comparison, header, &scan, look))
    } else {
        Answer::Estimate(estimate(&scan, snapshots.closest(since, now, &place), look))
    };
    let (others, same_disk) = others(&place, &scan);
    let report = Report {
        place: &place,
        space,
        now,
        since,
        answer,
        account,
        shared: scan.shared,
        problems: &scan.problems,
        others,
        same_disk,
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
        .and_then(|account| account.deleted.known());
    drop(report);
    drop(comparison);
    let header = Header {
        path: place.path().to_vec(),
        at: now,
        disk: place.disk.id().unwrap_or_default().to_vec(),
        space,
        inode: scan.tree.directories[ROOT as usize].inode,
        birth: scan.tree.directories[ROOT as usize].birth,
        files: scan.tree.total(),
        deleted,
    };
    // Whoever reads the answer may have seen enough. The snapshot is for the
    // next run.
    let is_saved =
        look.no_save || can_be_used(&place) && save(store.as_ref(), &header, &scan.tree, look)?;
    written?;
    Ok(if is_complete && is_saved && is_what_was_asked {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(INCOMPLETE)
    })
}

/// Only for a whole disk do its files and its numbers have to agree.
fn account(place: &Place, space: &Space, scan: &Scan, then: Option<&Header>) -> Option<Account> {
    place.disk.has_account().then(|| Account {
        used: space.used,
        files: scan.tree.total(),
        deleted: place.disk.deleted(scan.device),
        then: then.map(|header| Then {
            used: header.space.used,
            files: header.files,
            deleted: header.deleted,
        }),
    })
}

/// The places that were left out: those of other disks, and the full paths of
/// those on this one.
fn others<'a>(place: &Place, scan: &'a Scan) -> (Vec<&'a [u8]>, Vec<Vec<u8>>) {
    let kind = |kind| {
        let others = scan.others.iter().map(|path| &path[..]);
        others
            .filter(|path| place.disk.other(path) == kind)
            .collect::<Vec<_>>()
    };
    let same_disk = kind(Other::SameDisk);
    let mut same_disk: Vec<_> = same_disk.iter().map(|path| place.full(path)).collect();
    if place.disk.has_account() {
        same_disk.extend_from_slice(place.disk.volumes());
    }
    same_disk.sort();
    same_disk.dedup();
    (kind(Other::Disk), same_disk)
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

/// Whether a later run can know that a snapshot is of this disk. Another one
/// that is mounted in its place would otherwise look like growth and loss.
fn can_be_used(place: &Place) -> bool {
    let can_be_used = place.can_be_recognised();
    if !can_be_used {
        complain(
            &"no snapshot was saved: this disk has no identifier and no time of birth, so a \
              later run could take another disk for it",
        );
    }
    can_be_used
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
    let signal = || u8::try_from(signal.load(Ordering::Relaxed)).unwrap_or_default();
    let result = store.save(header, tree, look.keep.into(), &|| signal() != 0);
    let signal = signal();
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
                History::Gone(then) if place.has_file(&row.path) => History::IsSmall(then),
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
        mounted: comparison.mounted.clone(),
        hides: comparison.hides,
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
        unclear: rows(Age::Unclear, |recent| recent.unclear),
        ahead: scan.ahead,
        has_births: scan.has_births,
        snapshot,
    }
}

/// Writes the snapshots that there are.
pub(crate) fn list(is_json: bool) -> Result<ExitCode, Failure> {
    let listed = match Store::of_user() {
        Some(store) => store.list().map_err(|error| {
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
        refuse(file, error);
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
