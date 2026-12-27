//! The command line: arguments in, output and exit code out.

use std::fmt::Display;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::look;
use crate::when::{self, Since};

const WRONG_USAGE: u8 = 2;
pub(crate) const INCOMPLETE: u8 = 3;
pub(crate) const KILLED_BY_SIGNAL: u8 = 128;

const HELP: &str = "\
Each run saves a snapshot, which holds the names and sizes of the directories and
of the files from 1 MB. A run with a snapshot from around the moment that is asked
about, off by at most a quarter of the time since then, compares with it. One of
a directory above the path does too. A run without one estimates from the times
of the files. Kept are the last three
snapshots of a path and the last one of each day, and no more than 1 GB in total.

Sizes are what files take on the disk, in units of 1000. A file with several
names counts once. Other disks below the path are left out.

With --json, sizes are bytes and times are UTC:
  path, at, since     what is compared, at which moment, with which moment
  basis               snapshot, or file_times for an estimate
  disk                size, free and used, whole when the path holds all files of
                      the disk, and compresses when sizes are from before that
  shared              how much of the new and changed files from 1 MB is shared
                      with other files, which is known on APFS only
  account             for a whole disk, what is used: files, deleted for files
                      that are deleted and in use, and the rest, which is below 0
                      when files share or are compressed. With a snapshot also as it
                      was then. open names the deleted files, and all_processes
                      is false when you may not see those of other users.
                      unknown are deleted files that a loop device holds.
                      deleted is null on macOS while a network share is mounted
  unreadable          path and reason of each directory that could not be read
  other_disks         where other disks are mounted, which are left out
  same_disk           other volumes of this disk and second mounts of it, which
                      are left out too
With a snapshot:
  disk_then           size, free and used at that moment
  grew, shrank        bytes in total, rows with the places that hold most of it,
                      and elsewhere with the sum of the other places. A row has
                      then and now in bytes, and new or gone. Both are false and
                      then or now is null for a file that was or is under 1 MB,
                      or that came from outside the path. A row with rest leaves
                      out what is in other rows
  moved               bytes of what has another path, in no sum, and its path
                      in from and to
  unknown             directories that could be read only then or only now, in
                      no sum
  mounted             directories with a mount in one of the two runs, in no sum
As an estimate:
  new                 files that were made since then: bytes and files in total,
                      rows and elsewhere
  changed             the same for files that changed. They grew by at most this
  births_known        false when the disk does not record when a file was made.
                      New files are then in changed
  unclear             the same for files with only a new name, owner or
                      permissions, or that a program gave their old time back
  ahead               files with a time that is yet to come, after a wrong clock.
                      They count as changed or unclear, never as new
  A path that is not UTF-8 has its exact bytes in path_hex next to it.

Examples:
  diskgrew
  diskgrew --since 2d /home
  diskgrew --since \"2026-12-20 17:30\" /var
  diskgrew --quiet /srv

Exit codes:
  0    success
  1    the path could not be read, the output could not be written, or there is
       no snapshot for --since last
  2    wrong usage
  3    success, but a part of the disk could not be read or compared, or the
       snapshot could not be saved or used
  129, 130, 143  stopped by a signal";

const LIST_HELP: &str = "\
With --json, one object with snapshots: path, at, files with what all files took,
free, and bytes with the size of the snapshot itself.";

/// Shows what grew on a disk since last week, also on the first run
#[derive(Debug, Parser)]
#[command(name = "diskgrew", version, after_help = HELP, args_conflicts_with_subcommands = true, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    look: Look,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List the snapshots
    #[command(after_help = LIST_HELP)]
    List {
        /// Write one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Print the completion script for a shell
    Completions { shell: clap_complete::Shell },
    /// Print the manual page
    Man,
}

#[derive(Debug, clap::Args)]
#[expect(clippy::struct_excessive_bools, reason = "each one is an option")]
pub(crate) struct Look {
    /// The disk or directory to examine
    #[arg(value_name = "PATH", default_value = "/")]
    pub(crate) path: PathBuf,
    /// The moment to compare with: an age such as 12h, 7d or 2w, a date, a date
    /// and time, or last for the last snapshot
    #[arg(long, value_name = "WHEN", default_value = "7d", value_parser = since)]
    pub(crate) since: Since,
    /// Name directories at most this many levels below the path
    #[arg(long, value_name = "NUMBER")]
    pub(crate) depth: Option<u16>,
    /// Divide the growth over at most this many places
    #[arg(long, value_name = "NUMBER", default_value_t = 10, value_parser = clap::value_parser!(u16).range(1..=1000))]
    pub(crate) rows: u16,
    /// Keep the last snapshot of this many days
    #[arg(long, value_name = "DAYS", default_value_t = 30, value_parser = clap::value_parser!(u16).range(1..))]
    pub(crate) keep: u16,
    /// Save no snapshot and remove none
    #[arg(long)]
    pub(crate) no_save: bool,
    /// Write one JSON object
    #[arg(long)]
    pub(crate) json: bool,
    /// Save a snapshot and write only errors
    #[arg(long, short, conflicts_with_all = ["json", "no_save"])]
    pub(crate) quiet: bool,
    /// Tell on stderr why each directory could not be read
    #[arg(long, short)]
    pub(crate) verbose: bool,
}

fn since(text: &str) -> Result<Since, &'static str> {
    when::parse(text, Timestamp::now(), &TimeZone::system())
}

/// Runs the program with the arguments of the process.
pub fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => return explain(&error),
    };
    let result = match cli.command {
        None => look::look(&cli.look),
        Some(Command::List { json }) => look::list(json),
        Some(Command::Completions { shell }) => print(&completions(shell)),
        Some(Command::Man) => manual().and_then(|page| print(&page)),
    };
    match result {
        Ok(code) => code,
        Err(Failure::Told) => ExitCode::FAILURE,
        Err(Failure::Signal(code)) => ExitCode::from(code),
        Err(Failure::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        Err(Failure::Output(error)) => {
            complain(&format!("cannot write the output: {error}"));
            ExitCode::FAILURE
        }
    }
}

pub(crate) enum Failure {
    /// The reason is on stderr already.
    Told,
    Output(io::Error),
    /// The exit code after a signal.
    Signal(u8),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

/// Prints help and version to stdout, and wrong usage to stderr with the usage
/// line, which the parser leaves out for some errors.
fn explain(error: &clap::Error) -> ExitCode {
    let message = error.to_string();
    if !error.use_stderr() {
        return match io::stdout().write_all(message.as_bytes()) {
            Err(error) if error.kind() != io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
            _ => ExitCode::SUCCESS,
        };
    }
    let mut stderr = io::stderr();
    let _ = stderr.write_all(message.as_bytes());
    if !message.contains("Usage: ") {
        let _ = writeln!(stderr, "\n{}", Cli::command().render_usage());
    }
    ExitCode::from(WRONG_USAGE)
}

/// Writes a message to stderr. There is nowhere to report a failure to do so.
pub(crate) fn complain(message: &impl Display) {
    let _ = writeln!(io::stderr(), "diskgrew: {message}");
}

fn print(content: &[u8]) -> Result<ExitCode, Failure> {
    io::stdout().write_all(content)?;
    Ok(ExitCode::SUCCESS)
}

fn completions(shell: clap_complete::Shell) -> Vec<u8> {
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), "diskgrew", &mut script);
    script
}

fn manual() -> Result<Vec<u8>, Failure> {
    let mut page = Vec::new();
    clap_mangen::Man::new(Cli::command()).render(&mut page)?;
    Ok(page)
}
