//! The command line: arguments in, output and exit code out.

use std::fmt::Display;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::estimate::{Age, Recent};
use crate::json;
use crate::place::Place;
use crate::progress::Progress;
use crate::report::{self, Estimate, Report};
use crate::rows::{self, Limits, choose};
use crate::scan::{Scan, scan};
use crate::text::escape;
use crate::tree::Sum;
use crate::when::{self, Since};

const WRONG_USAGE: u8 = 2;
const INCOMPLETE: u8 = 3;
/// More threads than this slow each other down in the kernel.
const MOST_THREADS: usize = 8;

const HELP: &str = "\
Sizes are what files take on the disk, in units of 1000. A file with several
names counts once. Other disks below the path are left out.

With --json, sizes are bytes and times are UTC:
  path, at, since     what is compared, at which moment, with which moment
  basis               file_times: nothing was recorded at that moment
  disk                size, free and used, and whole when the path holds all
                      files of the disk
  new                 files that were made since then: bytes and files in total,
                      rows with the places that hold most of it, and elsewhere
                      with the sum of the other places. A row with rest leaves
                      out what is in other rows
  changed             the same for files that changed. They grew by at most this
  births_known        false when the disk does not record when a file was made.
                      New files are then in changed
  renamed             files with a new name, owner or permissions only, in none
                      of the sums
  unreadable          path and reason of each directory that could not be read
  other_disks         where other disks are mounted, which are left out
  A path that is not UTF-8 has its exact bytes in path_hex next to it.

Examples:
  diskgrew
  diskgrew --since 2d /home
  diskgrew --since \"2026-12-20 17:30\" /var

Exit codes:
  0    success
  1    nothing could be read or written
  2    wrong usage
  3    success, but a part of the disk could not be read";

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
    /// Print the completion script for a shell
    Completions { shell: clap_complete::Shell },
    /// Print the manual page
    Man,
}

#[derive(Debug, clap::Args)]
struct Look {
    /// The disk or directory to examine
    #[arg(value_name = "PATH", default_value = "/")]
    path: PathBuf,
    /// The moment to compare with: an age such as 12h, 7d or 2w, a date, or a
    /// date and time
    #[arg(long, value_name = "WHEN", default_value = "7d", value_parser = since)]
    since: Since,
    /// Name directories at most this many levels below the path
    #[arg(long, value_name = "NUMBER")]
    depth: Option<u16>,
    /// Divide the growth over at most this many places
    #[arg(long, value_name = "NUMBER", default_value_t = 10, value_parser = clap::value_parser!(u16).range(1..))]
    rows: u16,
    /// Write one JSON object
    #[arg(long)]
    json: bool,
    /// Tell on stderr why each directory could not be read
    #[arg(long, short)]
    verbose: bool,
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
        None => look(&cli.look),
        Some(Command::Completions { shell }) => print(&completions(shell)),
        Some(Command::Man) => manual().and_then(|page| print(&page)),
    };
    match result {
        Ok(code) => code,
        Err(Failure::Told) => ExitCode::FAILURE,
        Err(Failure::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        Err(Failure::Output(error)) => {
            complain(&format!("cannot write the output: {error}"));
            ExitCode::FAILURE
        }
    }
}

enum Failure {
    /// The reason is on stderr already.
    Told,
    Output(io::Error),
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
fn complain(message: &impl Display) {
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

fn look(look: &Look) -> Result<ExitCode, Failure> {
    let cannot_read = |error: io::Error| {
        let path = escape(std::os::unix::ffi::OsStrExt::as_bytes(
            look.path.as_os_str(),
        ));
        complain(&format!("cannot read {path}: {error}"));
        Failure::Told
    };
    let place = Place::find(&look.path).map_err(cannot_read)?;
    let directory = std::os::fd::AsFd::as_fd(&place.directory);
    let space = place
        .disk
        .space(directory)
        .map_err(|error| cannot_read(error.into()))?;
    let now = when::nanoseconds(Timestamp::now());
    let Since::At(since) = look.since;
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    let progress = Progress::start(true);
    let scan = scan(
        &place.directory,
        &place.disk,
        since,
        processors.min(MOST_THREADS),
        &progress,
    );
    drop(progress);
    let scan = scan.map_err(cannot_read)?;
    if look.verbose {
        for problem in &scan.problems {
            let path = escape(&place.full(&problem.path));
            complain(&format!("cannot read {path}: {}", report::reason(problem)));
        }
    }
    let others = scan.others.iter().map(|path| &path[..]);
    let report = Report {
        place: &place,
        space,
        now,
        since,
        estimate: estimate(&scan, look),
        problems: &scan.problems,
        others: others
            .filter(|path| place.disk.is_worth_naming(path))
            .collect(),
    };
    let mut out = BufWriter::new(io::stdout().lock());
    if look.json {
        json::write(&report, &mut out)?;
    } else {
        report.text(&mut out)?;
    }
    out.flush()?;
    Ok(if scan.problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(INCOMPLETE)
    })
}

fn estimate(scan: &Scan, look: &Look) -> Estimate {
    let limits = Limits {
        rows: look.rows.into(),
        depth: look.depth.map_or(usize::MAX, usize::from),
    };
    let places = |age: Age, part: fn(&Recent) -> Sum| {
        let directories: Vec<_> = scan
            .tree
            .directories
            .iter()
            .zip(&scan.recent)
            .map(|(directory, recent)| rows::Place {
                parent: directory.parent,
                name: &directory.name,
                sum: part(recent),
            })
            .collect();
        let files = scan.tree.files.iter().zip(&scan.ages);
        let files: Vec<_> = files
            .filter(|&(_, &is)| is == age)
            .map(|(file, _)| rows::Place {
                parent: file.directory,
                name: &file.name,
                sum: Sum::file(file.bytes),
            })
            .collect();
        choose(&directories, &files, limits)
    };
    Estimate {
        new: places(Age::New, |recent| recent.new),
        changed: places(Age::Changed, |recent| recent.changed),
        renamed: scan.renamed,
        has_births: scan.has_births,
    }
}
