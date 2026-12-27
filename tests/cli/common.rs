use std::fs::{self, File, FileTimes};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use tempfile::TempDir;

pub(crate) const BINARY: &str = env!("CARGO_BIN_EXE_diskgrew");
pub(crate) const MB: usize = 1_000_000;

/// A directory `disk` to examine, and next to it a home for the program.
pub(crate) struct Tree(TempDir);

impl Tree {
    pub(crate) fn new() -> Self {
        let tree = Self(TempDir::new().unwrap());
        fs::create_dir(tree.root()).unwrap();
        tree
    }

    /// The examined directory, by its real path.
    pub(crate) fn root(&self) -> PathBuf {
        self.0.path().canonicalize().unwrap().join("disk")
    }

    pub(crate) fn path(&self, path: impl AsRef<Path>) -> PathBuf {
        self.root().join(path)
    }

    /// Writes a file that takes its whole size, on every file system.
    pub(crate) fn write(&self, path: impl AsRef<Path>, bytes: usize) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut seed = 0x9e37_79b9_u32;
        let content = std::iter::repeat_with(|| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed.to_le_bytes()[0]
        });
        let mut file = File::create(path).unwrap();
        file.write_all(&content.take(bytes).collect::<Vec<_>>())
            .unwrap();
        file.sync_all().unwrap();
    }

    pub(crate) fn append(&self, path: &str, bytes: usize) {
        let mut file = File::options().append(true).open(self.path(path)).unwrap();
        file.write_all(&vec![1; bytes]).unwrap();
        file.sync_all().unwrap();
    }

    /// Writes one byte far away from the start, with nothing before it.
    pub(crate) fn sparse(&self, path: &str, bytes: u64) {
        let mut file = File::create(self.path(path)).unwrap();
        file.seek(SeekFrom::Start(bytes)).unwrap();
        file.write_all(b"x").unwrap();
        file.sync_all().unwrap();
    }

    /// Gives a file the date of long ago, as programs that unpack do.
    pub(crate) fn backdate(&self, path: &str) {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let file = File::open(self.path(path)).unwrap();
        file.set_times(FileTimes::new().set_modified(time)).unwrap();
    }

    /// A moment after everything that was written before the call, and before
    /// everything that is written after it, by the clock of the file system.
    pub(crate) fn moment(&self) -> String {
        let stamp = |name: &str| {
            let path = self.0.path().join(name);
            let _ = fs::remove_file(&path);
            File::create(&path).unwrap();
            let file = fs::metadata(path).unwrap();
            (file.ctime(), file.ctime_nsec())
        };
        let before = stamp("clock");
        let moment = wait_for(|| Some(stamp("clock")).filter(|&now| now > before));
        wait_for(|| Some(()).filter(|()| stamp("clock") > moment));
        let time = jiff::Timestamp::new(moment.0, i32::try_from(moment.1).unwrap()).unwrap();
        time.to_string()
    }

    /// What the files take, by the count of `du`, in blocks of 1024 bytes.
    pub(crate) fn du(&self) -> u64 {
        let output = Command::new("du")
            .arg("-skx")
            .arg(self.root())
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        text.split_whitespace().next().unwrap().parse().unwrap()
    }

    pub(crate) fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(BINARY);
        command
            .current_dir(self.root())
            .env("XDG_STATE_HOME", self.0.path().join("state"))
            .env("TZ", "UTC")
            .args(arguments);
        command
    }

    pub(crate) fn run(&self, arguments: &[&str]) -> Run {
        Run::from(self.command(arguments).output().unwrap())
    }

    /// The snapshots, from the oldest on.
    pub(crate) fn snapshots(&self) -> Vec<PathBuf> {
        let entries = fs::read_dir(self.state());
        let files = entries
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path());
        let mut files: Vec<PathBuf> = files.collect();
        files.sort();
        files
    }

    pub(crate) fn state(&self) -> PathBuf {
        self.0.path().join("state/diskgrew")
    }

    /// Saves a snapshot, and says nothing.
    pub(crate) fn save(&self) {
        let run = self.run(&["--quiet", "."]);
        assert_eq!(
            (run.code, run.stdout.as_str(), run.stderr.as_str()),
            (Some(0), "", "")
        );
    }

    /// What `--json` says about the examined directory, after a success. Saves
    /// nothing.
    pub(crate) fn json(&self, arguments: &[&str]) -> Value {
        let run = self.run(&[&["--json", "--no-save", "."], arguments].concat());
        assert_eq!((run.code, run.stderr.as_str()), (Some(0), ""));
        serde_json::from_str(&run.stdout).unwrap()
    }
}

pub(crate) fn wait_for<T>(mut look: impl FnMut() -> Option<T>) -> T {
    loop {
        if let Some(found) = look() {
            return found;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The rows of a section of `--json`: the path below the examined directory and
/// the size in whole megabytes.
pub(crate) fn rows(tree: &Tree, section: &Value) -> Vec<(String, u64)> {
    let root = tree.root();
    let rows = section["rows"].as_array().unwrap().iter();
    rows.map(|row| {
        let path = Path::new(row["path"].as_str().unwrap());
        let path = path.strip_prefix(&root).unwrap().to_str().unwrap();
        (path.to_owned(), row["bytes"].as_u64().unwrap() / 1_000_000)
    })
    .collect()
}

/// What a finished run left behind.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) code: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl From<Output> for Run {
    fn from(output: Output) -> Self {
        Self {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

/// Whether the tests run as a user that permissions do not stop, which leaves
/// some of them out. A worker never may.
pub(crate) fn is_root() -> bool {
    let is_root = rustix::process::geteuid().is_root();
    assert!(
        !is_root || std::env::var_os("CI").is_none(),
        "run the tests as an ordinary user"
    );
    is_root
}
