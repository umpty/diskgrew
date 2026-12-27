//! Writes a result for programs. Fields are added and never renamed or removed.

use std::fmt::Write as _;
use std::io::{self, Write};

use serde::Serialize;

use crate::place::Place;
use crate::report::{Report, reason};
use crate::rows::Rows;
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
    new: Section,
    changed: Section,
    births_known: bool,
    renamed: Files,
    unreadable: Vec<Unreadable>,
    other_disks: Vec<Path>,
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
    size: u64,
    free: u64,
    used: u64,
    whole: bool,
}

#[derive(Serialize)]
struct Files {
    bytes: u64,
    files: u64,
}

#[derive(Serialize)]
struct Section {
    #[serde(flatten)]
    total: Files,
    rows: Vec<Row>,
    elsewhere: Files,
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    path: Path,
    #[serde(flatten)]
    sum: Files,
    rest: bool,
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

pub(crate) fn write(report: &Report<'_>, out: &mut impl Write) -> io::Result<()> {
    let place = report.place;
    let estimate = &report.estimate;
    let json = Json {
        path: place.path().into(),
        at: time(report.now),
        since: time(report.since),
        basis: "file_times",
        disk: Disk {
            size: report.space.size,
            free: report.space.free,
            used: report.space.used,
            whole: place.disk.is_whole(),
        },
        new: section(place, &estimate.new),
        changed: section(place, &estimate.changed),
        births_known: estimate.has_births,
        renamed: estimate.renamed.into(),
        unreadable: report
            .problems
            .iter()
            .map(|problem| Unreadable {
                path: full(place, &problem.path),
                reason: reason(problem),
            })
            .collect(),
        other_disks: report.others.iter().map(|path| full(place, path)).collect(),
    };
    serde_json::to_writer(&mut *out, &json)?;
    out.write_all(b"\n")
}

fn time(moment: Moment) -> String {
    timestamp(moment).to_string()
}

fn full(place: &Place, below: &[u8]) -> Path {
    place.full(below)[..].into()
}

fn section(place: &Place, rows: &Rows) -> Section {
    Section {
        total: rows.total.into(),
        rows: rows
            .shown
            .iter()
            .map(|row| Row {
                path: full(place, &row.path),
                sum: row.sum.into(),
                rest: row.is_rest,
            })
            .collect(),
        elsewhere: rows.elsewhere.into(),
    }
}
