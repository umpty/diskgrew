//! Measures the budgets of `docs/brief.md` and fails when one is exceeded.
//!
//! Uses a tree of 200,000 files in 10,000 directories in `target/budgets`, which
//! is made on the first run. The budgets are for 1,000,000 files, which
//! `BUDGET_FILES` asks for on a machine that is made for it.
#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

const BINARY: &str = env!("CARGO_BIN_EXE_diskgrew");
const FILES: u64 = 200_000;
const FILES_IN_EACH: u64 = 20;
const STARTS: usize = 200;
const ROUNDS: usize = 5;
const MAX_START: Duration = Duration::from_millis(50);
const MAX_SCAN: Duration = Duration::from_secs(5);
const MAX_RESIDENT_MB: u64 = 200;

fn main() -> ExitCode {
    match measure() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) | Err(_) => ExitCode::FAILURE,
    }
}

/// Returns whether every budget is met.
fn measure() -> io::Result<bool> {
    let mut out = io::stdout().lock();
    let asked = std::env::var("BUDGET_FILES").ok();
    let files = asked.and_then(|files| files.parse().ok()).unwrap_or(FILES);
    let tree = tree(files);
    let state = tree.with_extension("state");
    let _ = fs::remove_dir_all(&state);
    let mut starts: Vec<Duration> = (0..STARTS).map(|_| time(&state, &["--version"])).collect();
    starts.sort();
    let (start, slowest) = (starts[STARTS * 99 / 100], starts[STARTS - 1]);
    writeln!(
        out,
        "start, 99th percentile: {start:?}, slowest: {slowest:?}"
    )?;

    let tree = tree.to_str().unwrap_or_default();
    let mut worst = Duration::ZERO;
    for (what, arguments) in [
        ("estimate", &["--no-save", tree][..]),
        ("estimate and snapshot", &[tree]),
        ("comparison and snapshot", &["--since", "last", tree]),
    ] {
        let mut times: Vec<Duration> = (0..ROUNDS).map(|_| time(&state, arguments)).collect();
        times.sort();
        let (median, slowest) = (times[ROUNDS / 2], times[ROUNDS - 1]);
        writeln!(
            out,
            "{what} on {files} files: {median:?}, slowest: {slowest:?}"
        )?;
        worst = worst.max(median);
    }
    let resident = resident_mb(&state, &["--since", "last", tree]);
    writeln!(out, "resident memory of a comparison: {resident:?} MB")?;
    let snapshots = fs::read_dir(state.join("diskgrew"))?;
    let snapshot = snapshots
        .flatten()
        .next()
        .and_then(|entry| entry.metadata().ok());
    writeln!(
        out,
        "size of a snapshot: {:?} bytes",
        snapshot.map(|about| about.len())
    )?;

    let is_within = start < MAX_START
        && worst < MAX_SCAN
        && resident.is_some_and(|resident| resident < MAX_RESIDENT_MB);
    writeln!(
        out,
        "{}",
        if is_within {
            "within budget"
        } else {
            "OVER BUDGET"
        }
    )?;
    Ok(is_within)
}

fn command(state: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(arguments[0]);
    command
        .args(&arguments[1..])
        .env("XDG_STATE_HOME", state)
        .stdout(Stdio::null());
    command
}

fn time(state: &Path, arguments: &[&str]) -> Duration {
    let start = Instant::now();
    let arguments = [&[BINARY], arguments].concat();
    let status = command(state, &arguments).stderr(Stdio::null()).status();
    assert!(
        status.expect("the program starts").success(),
        "{arguments:?}"
    );
    start.elapsed()
}

/// Asks the `time` of the system, which reports bytes on macOS and KiB on Linux.
fn resident_mb(state: &Path, arguments: &[&str]) -> Option<u64> {
    let (option, label, unit) = if cfg!(target_os = "macos") {
        ("-l", "maximum resident set size", 1)
    } else {
        ("-v", "Maximum resident set size", 1024)
    };
    let arguments = [&["/usr/bin/time", option, BINARY], arguments].concat();
    let output = command(state, &arguments).output().ok()?;
    let report = String::from_utf8(output.stderr).ok()?;
    let line = report.lines().find(|line| line.contains(label))?;
    let number = line
        .split_whitespace()
        .find_map(|word| word.parse::<u64>().ok())?;
    Some(number * unit / 1_000_000)
}

/// Directories lie in each other by a hundred. Every hundredth file has a second
/// name, and every thousandth is large.
fn tree(files: u64) -> PathBuf {
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/budgets/{files}"));
    let complete = tree.with_extension("complete");
    if complete.exists() {
        return tree;
    }
    for directory in 0..files / FILES_IN_EACH {
        let path = tree.join(format!("group-{}/package-{directory}", directory % 100));
        fs::create_dir_all(&path).expect("the tree can be made");
        for file in 0..FILES_IN_EACH {
            let number = directory * FILES_IN_EACH + file;
            let name = path.join(format!("file-{number}.txt"));
            let mut content = File::create(&name).expect("the tree can be made");
            let length = if number.is_multiple_of(1000) {
                1_100_000
            } else {
                number % 300
            };
            content
                .write_all(&vec![b'x'; usize::try_from(length).unwrap_or(0)])
                .expect("the tree can be made");
            if number.is_multiple_of(100) {
                fs::hard_link(&name, path.join("same")).expect("the tree can be made");
            }
        }
    }
    File::create(complete).expect("the tree can be made");
    tree
}
