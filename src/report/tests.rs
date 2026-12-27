//! Two answers with everything in them, which the tests of the JSON use too.

use rustix::io::Errno;

use super::*;
use crate::compare::Change;
use crate::rows::What;
use crate::system::Deleted;
use crate::tree::ROOT;

const GB: u64 = 1_000_000_000;
/// 2026-12-27 12:00 UTC.
const NOW: Moment = 1_798_372_800_000_000_000;
const WEEK: Moment = 604_800_000_000_000;

fn row(path: &str, bytes: u64, files: u64) -> Row {
    Row {
        path: path.as_bytes().to_vec(),
        sum: Sum { bytes, files },
        what: What::Directory(ROOT),
        is_rest: path == "var",
    }
}

fn rows(shown: Vec<Row>, elsewhere: Sum) -> Rows {
    let total = shown.iter().map(|row| row.sum).sum::<Sum>() + elsewhere;
    Rows {
        total,
        shown,
        elsewhere,
    }
}

fn deleted(program: &str, process: u32, bytes: u64) -> Deleted {
    Deleted {
        process,
        program: program.as_bytes().to_vec(),
        bytes,
    }
}

fn report(place: &Place, answer: Answer) -> Report<'_> {
    Report {
        place,
        space: Space {
            size: 500 * GB,
            free: 11 * GB,
            used: 489 * GB,
        },
        now: NOW,
        since: NOW - WEEK,
        answer,
        account: None,
        shared: 0,
        problems: &[],
        others: Vec::new(),
        same_disk: Vec::new(),
    }
}

/// Hands a report over, because it borrows what it is about.
pub(crate) fn with(make: fn(&Place) -> Report<'_>, use_it: fn(&Report<'_>) -> String) -> String {
    use_it(&make(&Place::called("/")))
}

pub(crate) fn estimated_disk(place: &Place) -> Report<'_> {
    let new = vec![
        row("var/lib/docker", 38 * GB, 1204),
        row("home/anna/a\nb", 12 * GB, 1),
        row("var", GB, 7),
    ];
    let estimate = Estimate {
        new: rows(
            new,
            Sum {
                bytes: 2000,
                files: 3,
            },
        ),
        changed: rows(vec![row("var/log", 6 * GB, 41)], Sum::default()),
        unclear: rows(vec![row("srv/image", 7000, 2)], Sum::default()),
        ahead: Sum {
            bytes: 6000,
            files: 1,
        },
        has_births: true,
        snapshot: Some(NOW - WEEK / 7),
    };
    let files = [
        deleted("postgres", 812, 5 * GB),
        deleted("evil\x1b[2J", 9, 2 * GB),
        deleted("tail", 10, GB),
        deleted("tail", 11, GB),
        deleted("tail", 12, 1000),
    ];
    Report {
        account: Some(Account {
            used: 489 * GB,
            files: 470 * GB,
            deleted: AllDeleted {
                files: files.to_vec(),
                is_complete: false,
                is_unasked: false,
                unknown: vec![b"/images/a".to_vec()],
            },
            then: None,
        }),
        shared: 3 * GB,
        others: vec![b"home", b"mnt/x\xff"],
        same_disk: vec![b"/volume".to_vec()],
        ..report(place, Answer::Estimate(estimate))
    }
}

pub(crate) fn compared_disk(place: &Place) -> Report<'_> {
    const PROBLEMS: &[Problem] = &[];
    let change = |then, now| History::Changed(Change { then, now });
    let grew = vec![
        row("var/lib/docker", 38 * GB, 0),
        row("home/anna/models", 12 * GB, 0),
        row("var/log/debug", 2 * GB, 0),
        row("var", GB, 0),
    ];
    let shrank = vec![
        row("home/anna/old", 12 * GB, 0),
        row("srv/log", 3 * GB, 0),
        row("srv/www", GB, 0),
    ];
    let moved = |from: &str, to: &str, bytes| Moved {
        from: from.as_bytes().to_vec(),
        to: to.as_bytes().to_vec(),
        bytes,
    };
    let exact = Exact {
        then: Space {
            size: 500 * GB,
            free: 48 * GB,
            used: 452 * GB,
        },
        grew: ExactRows {
            rows: rows(
                grew,
                Sum {
                    bytes: 5000,
                    files: 0,
                },
            ),
            past: vec![
                change(12 * GB, 50 * GB),
                History::New(12 * GB),
                History::WasSmall(2 * GB),
                change(GB, 80 * GB),
            ],
        },
        shrank: ExactRows {
            rows: rows(shrank, Sum::default()),
            past: vec![
                History::Gone(12 * GB),
                History::IsSmall(3 * GB),
                change(4 * GB, 9 * GB),
            ],
        },
        moved: vec![
            moved("srv/a", "srv/archive/a", 30 * GB),
            moved("srv/b", "srv/archive/b", 2 * GB),
            moved("srv/c", "srv/archive/c", GB),
            moved("srv/d", "srv/archive/d", 10),
        ],
        named: 2,
        unknown: vec![b"root".to_vec()],
        mounted: vec![b"mnt/stick".to_vec()],
        hides: false,
    };
    Report {
        account: Some(Account {
            used: 489 * GB,
            files: 495 * GB,
            deleted: AllDeleted {
                files: Vec::new(),
                is_complete: true,
                is_unasked: false,
                unknown: Vec::new(),
            },
            then: Some(Then {
                used: 452 * GB,
                files: 450 * GB,
                deleted: Some(GB),
            }),
        }),
        problems: PROBLEMS,
        ..report(place, Answer::Exact(exact))
    }
}

fn written(report: &Report<'_>) -> String {
    let mut out = Vec::new();
    report.text(&mut out).unwrap();
    // The moments depend on the time zone of the machine.
    let moments = [
        (local(NOW - WEEK), "2026-12-20 12:00"),
        (local_exact(NOW - WEEK / 7), "2026-12-26 12:00:00"),
    ];
    let text = String::from_utf8(out).unwrap();
    moments
        .iter()
        .fold(text, |text, (local, fixed)| text.replace(local, fixed))
}

#[test]
fn writes_an_estimate() {
    insta::assert_snapshot!(with(estimated_disk, written));
}

#[test]
fn writes_a_comparison() {
    insta::assert_snapshot!(with(compared_disk, written));
}

#[test]
fn says_when_new_files_cannot_be_told_from_changed_ones() {
    let text = with(
        |place| {
            let mut report = estimated_disk(place);
            if let Answer::Estimate(estimate) = &mut report.answer {
                estimate.has_births = false;
                estimate.new = Rows::default();
            }
            report
        },
        written,
    );
    assert!(!text.contains("New files, "), "{text}");
    assert!(
        text.contains("\nNew or changed files, grew by at most 6.0 GB\n"),
        "{text}"
    );
}

#[test]
fn names_a_few_directories_and_counts_the_rest() {
    let place = Place::called("/");
    let problem = |path: &str, reason| Problem {
        path: path.as_bytes().to_vec(),
        reason,
    };
    let problems = [
        problem("a", Reason::System(Errno::ACCESS)),
        problem("b", Reason::TooDeep),
        problem("c", Reason::TooMany),
        problem("d", Reason::System(Errno::IO)),
    ];
    let mut report = compared_disk(&place);
    report.problems = &problems;
    assert!(!report.is_complete());
    assert_eq!(
        report.gaps_in_one_line(),
        "Could not read 4 directories: /a, /b, /c and 1 more. \
         Could not compare 1 directory that only one of the two runs could read: /root. \
         Could not compare 1 directory with a mount in only one of the two runs: /mnt/stick"
    );
    let reasons: Vec<String> = problems.iter().map(reason).collect();
    assert_eq!(
        reasons,
        [
            "Permission denied (os error 13)",
            "too many directories in each other",
            "too many directories",
            "Input/output error (os error 5)",
        ]
    );
}

#[test]
fn says_when_deleted_files_were_not_looked_for() {
    let text = with(
        |place| {
            let mut report = compared_disk(place);
            if let Some(account) = &mut report.account {
                account.deleted = AllDeleted::unasked();
            }
            report
        },
        written,
    );
    let line = "?            in deleted files that are in use: not asked while a network share";
    assert!(text.contains(line), "{text}");
}
