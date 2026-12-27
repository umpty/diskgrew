//! Writes a result for programs. Fields are added and never renamed or removed.

use std::fmt::Write as _;
use std::io::{self, Write};

use serde::Serialize;

use crate::compare::History;
use crate::place::Place;
use crate::report::{self, Estimate, Exact, ExactRows, Report, reason};
use crate::rows::Rows;
use crate::store::Saved;
use crate::system;
use crate::tree::{Moment, Sum};
use crate::when::timestamp;

#[derive(Serialize)]
struct Json {
    #[serde(flatten)]
    path: Path,
    at: String,
    since: String,
    basis: &'static str,
    disk: Disk,
    #[serde(flatten)]
    answer: Answer,
    shared: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<Account>,
    unreadable: Vec<Unreadable>,
    other_disks: Vec<Path>,
    same_disk: Vec<Path>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Answer {
    Estimate {
        new: Section<EstimatedRow>,
        changed: Section<EstimatedRow>,
        births_known: bool,
        unclear: Section<EstimatedRow>,
        ahead: Files,
    },
    Exact {
        disk_then: Space,
        grew: Section<ExactRow>,
        shrank: Section<ExactRow>,
        moved: Vec<Moved>,
        unknown: Vec<Path>,
        mounted: Vec<Path>,
    },
}

/// `path_hex` holds the exact bytes when they are not UTF-8, and `path` is then
/// an approximation.
#[derive(Serialize)]
struct Path {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_hex: Option<String>,
}

#[derive(Serialize)]
struct Disk {
    #[serde(flatten)]
    space: Space,
    whole: bool,
    compresses: bool,
}

#[derive(Serialize)]
struct Space {
    size: u64,
    free: u64,
    used: u64,
}

#[derive(Serialize)]
struct Account {
    files: u64,
    deleted: Option<u64>,
    rest: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    files_then: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted_then: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rest_then: Option<i64>,
    open: Vec<Open>,
    all_processes: bool,
    unknown: Vec<Path>,
}

#[derive(Serialize)]
struct Open {
    bytes: u64,
    process: u32,
    program: String,
}

#[derive(Serialize)]
struct Files {
    bytes: u64,
    files: u64,
}

#[derive(Serialize)]
struct Section<Row> {
    #[serde(flatten)]
    total: Total,
    rows: Vec<Row>,
    elsewhere: Total,
}

#[derive(Serialize)]
struct Total {
    bytes: u64,
    /// Only an estimate counts files.
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<u64>,
}

#[derive(Serialize)]
struct EstimatedRow {
    #[serde(flatten)]
    path: Path,
    #[serde(flatten)]
    sum: Files,
    rest: bool,
}

#[derive(Serialize)]
struct ExactRow {
    #[serde(flatten)]
    path: Path,
    bytes: u64,
    rest: bool,
    then: Option<u64>,
    now: Option<u64>,
    new: bool,
    gone: bool,
}

#[derive(Serialize)]
struct Moved {
    from: Path,
    to: Path,
    bytes: u64,
}

#[derive(Serialize)]
struct Snapshots {
    snapshots: Vec<Snapshot>,
}

#[derive(Serialize)]
struct Snapshot {
    #[serde(flatten)]
    path: Path,
    at: String,
    files: u64,
    free: u64,
    bytes: u64,
}

#[derive(Serialize)]
struct Unreadable {
    #[serde(flatten)]
    path: Path,
    reason: String,
}

impl From<Sum> for Files {
    fn from(sum: Sum) -> Self {
        Self {
            bytes: sum.bytes,
            files: sum.files,
        }
    }
}

impl From<&[u8]> for Path {
    fn from(path: &[u8]) -> Self {
        let path_hex = std::str::from_utf8(path).is_err().then(|| {
            path.iter().fold(String::new(), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            })
        });
        Self {
            path: String::from_utf8_lossy(path).into_owned(),
            path_hex,
        }
    }
}

impl From<system::Space> for Space {
    fn from(space: system::Space) -> Self {
        let system::Space { size, free, used } = space;
        Self { size, free, used }
    }
}

pub(crate) fn report(report: &Report<'_>, out: &mut impl Write) -> io::Result<()> {
    let place = report.place;
    let (basis, answer) = match &report.answer {
        report::Answer::Estimate(estimate) => ("file_times", estimated(place, estimate)),
        report::Answer::Exact(exact) => ("snapshot", compared(place, exact)),
    };
    let unreadable = report.problems.iter().map(|problem| Unreadable {
        path: full(place, &problem.path),
        reason: reason(problem),
    });
    let json = Json {
        path: place.path().into(),
        at: time(report.now),
        since: time(report.since),
        basis,
        disk: Disk {
            space: report.space.into(),
            whole: report.is_whole(),
            compresses: place.disk.hides_compression(),
        },
        answer,
        shared: report.shared,
        account: report.account.as_ref().map(account),
        unreadable: unreadable.collect(),
        other_disks: report.others.iter().map(|path| full(place, path)).collect(),
        same_disk: report
            .same_disk
            .iter()
            .map(|path| path[..].into())
            .collect(),
    };
    line(&json, out)
}

pub(crate) fn snapshots(saved: &[Saved], out: &mut impl Write) -> io::Result<()> {
    let snapshots = saved.iter().map(|saved| Snapshot {
        path: saved.header.path[..].into(),
        at: time(saved.header.at),
        files: saved.header.files,
        free: saved.header.space.free,
        bytes: saved.bytes,
    });
    line(
        &Snapshots {
            snapshots: snapshots.collect(),
        },
        out,
    )
}

fn line(json: &impl Serialize, out: &mut impl Write) -> io::Result<()> {
    serde_json::to_writer(&mut *out, json)?;
    out.write_all(b"\n")
}

fn account(account: &report::Account) -> Account {
    let open = account.deleted.files.iter().map(|file| Open {
        bytes: file.bytes,
        process: file.process,
        program: String::from_utf8_lossy(&file.program).into_owned(),
    });
    let then = account.then.as_ref();
    Account {
        files: account.files,
        deleted: account.deleted.known(),
        rest: account.rest(),
        files_then: then.map(|then| then.files),
        deleted_then: then.and_then(|then| then.deleted),
        rest_then: account.rest_then(),
        open: open.collect(),
        all_processes: account.deleted.is_complete,
        unknown: account
            .deleted
            .unknown
            .iter()
            .map(|path| path[..].into())
            .collect(),
    }
}

fn time(moment: Moment) -> String {
    timestamp(moment).to_string()
}

fn full(place: &Place, below: &[u8]) -> Path {
    place.full(below)[..].into()
}

fn estimated(place: &Place, estimate: &Estimate) -> Answer {
    let total = |sum: Sum| Total {
        bytes: sum.bytes,
        files: Some(sum.files),
    };
    let section = |rows: &Rows| {
        let shown = rows.shown.iter().map(|row| EstimatedRow {
            path: full(place, &row.path),
            sum: row.sum.into(),
            rest: row.is_rest,
        });
        Section {
            total: total(rows.total),
            rows: shown.collect(),
            elsewhere: total(rows.elsewhere),
        }
    };
    Answer::Estimate {
        new: section(&estimate.new),
        changed: section(&estimate.changed),
        births_known: estimate.has_births,
        unclear: section(&estimate.unclear),
        ahead: estimate.ahead.into(),
    }
}

fn compared(place: &Place, exact: &Exact) -> Answer {
    let total = |sum: Sum| Total {
        bytes: sum.bytes,
        files: None,
    };
    let section = |ExactRows { rows, past }: &ExactRows| {
        let shown = rows.shown.iter().zip(past).map(|(row, &past)| {
            let (then, now) = match past {
                History::New(now) => (Some(0), Some(now)),
                History::Gone(then) => (Some(then), Some(0)),
                History::Changed(change) => (Some(change.then), Some(change.now)),
                History::WasSmall(now) => (None, Some(now)),
                History::IsSmall(then) => (Some(then), None),
            };
            ExactRow {
                path: full(place, &row.path),
                bytes: row.sum.bytes,
                rest: row.is_rest,
                then,
                now,
                new: matches!(past, History::New(_)),
                gone: matches!(past, History::Gone(_)),
            }
        });
        Section {
            total: total(rows.total),
            rows: shown.collect(),
            elsewhere: total(rows.elsewhere),
        }
    };
    let moved = exact.moved.iter().map(|moved| Moved {
        from: full(place, &moved.from),
        to: full(place, &moved.to),
        bytes: moved.bytes,
    });
    Answer::Exact {
        disk_then: exact.then.into(),
        grew: section(&exact.grew),
        shrank: section(&exact.shrank),
        moved: moved.collect(),
        unknown: exact.unknown.iter().map(|path| full(place, path)).collect(),
        mounted: exact.mounted.iter().map(|path| full(place, path)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::tests::{compared_disk, estimated_disk, with};

    fn written(report: &Report<'_>) -> String {
        let mut out = Vec::new();
        super::report(report, &mut out).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
        serde_json::to_string_pretty(&json).unwrap()
    }

    #[test]
    fn writes_an_estimate() {
        insta::assert_snapshot!(with(estimated_disk, written));
    }

    #[test]
    fn writes_a_comparison() {
        insta::assert_snapshot!(with(compared_disk, written));
    }
}
