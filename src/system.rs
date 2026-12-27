//! What differs between Linux and macOS.

use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{CWD, Mode, OFlags, openat};
use rustix::io::Result;

use crate::tree::Moment;

#[cfg(target_os = "linux")]
#[path = "system/linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "system/macos.rs"]
mod platform;

pub(crate) use platform::{Disk, Lister, shared_bytes};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Directory,
    /// Its content is in the cloud, and reading it would download it.
    CloudDirectory,
    /// Anything that is not a directory.
    File,
}

/// One name in a directory.
#[derive(Debug, Clone)]
pub(crate) struct Entry<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) kind: Kind,
    /// Whether something else is mounted on it.
    pub(crate) is_mount: bool,
    pub(crate) device: u64,
    pub(crate) inode: u64,
    /// How many names the file has.
    pub(crate) names: u32,
    /// What it takes on the disk.
    pub(crate) bytes: u64,
    /// Whether other files can share a part of that.
    pub(crate) can_share: bool,
    pub(crate) born: Option<Moment>,
    /// The last change of the content, as far as programs leave it alone.
    pub(crate) modified: Moment,
    /// The last change of anything. No program can set it.
    pub(crate) changed: Moment,
}

#[cfg(target_os = "linux")]
impl<'a> Entry<'a> {
    /// A name with something mounted on it, about which nothing was asked.
    pub(crate) fn mount(name: &'a [u8], is_directory: bool) -> Self {
        Self {
            name,
            kind: if is_directory {
                Kind::Directory
            } else {
                Kind::File
            },
            is_mount: true,
            device: 0,
            inode: 0,
            names: 1,
            bytes: 0,
            can_share: false,
            born: None,
            modified: 0,
            changed: 0,
        }
    }
}

/// What is mounted at a place below the scanned path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    target_os = "macos",
    expect(dead_code, reason = "macOS has only the first")
)]
pub(crate) enum Other {
    Disk,
    /// Another volume of the scanned disk, or a second mount of it.
    SameDisk,
    /// A window on the kernel, or memory.
    NoDisk,
}

/// A file without a name that a program still has open. The disk gets its space
/// back when the program closes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Deleted {
    /// The process with the lowest number that has it open.
    pub(crate) process: u32,
    pub(crate) program: Vec<u8>,
    pub(crate) bytes: u64,
}

/// The deleted files of one disk that are open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AllDeleted {
    /// The largest first.
    pub(crate) files: Vec<Deleted>,
    /// Whether every process could be asked.
    pub(crate) is_complete: bool,
    /// Whether nobody was asked, because the answer may never come.
    pub(crate) is_unasked: bool,
    /// The old names of files that the system itself holds. Neither their size
    /// nor their disk is known.
    pub(crate) unknown: Vec<Vec<u8>>,
}

impl AllDeleted {
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn unasked() -> Self {
        Self {
            is_unasked: true,
            ..Self::default()
        }
    }

    /// What they take together, when that was asked.
    pub(crate) fn known(&self) -> Option<u64> {
        (!self.is_unasked).then(|| self.bytes())
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.files
            .iter()
            .map(|file| file.bytes)
            .fold(0, u64::saturating_add)
    }

    /// Takes what each process has open, with the number that tells its files
    /// apart.
    fn new(mut open: Vec<(u64, Deleted)>, is_complete: bool) -> Self {
        open.sort_by_key(|(file, deleted)| (*file, deleted.process));
        open.dedup_by_key(|(file, _)| *file);
        let mut files: Vec<Deleted> = open.into_iter().map(|(_, deleted)| deleted).collect();
        files.sort_by_key(|file| (std::cmp::Reverse(file.bytes), file.process));
        Self {
            files,
            is_complete,
            is_unasked: false,
            unknown: Vec::new(),
        }
    }
}

/// What the time of birth of a file is worth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Births {
    /// Set by the system, and by nothing else.
    #[cfg_attr(
        all(target_os = "macos", not(test)),
        expect(dead_code, reason = "macOS lets programs set it")
    )]
    Exact,
    /// Programs can set it to an earlier time, but inodes are numbered in the
    /// order of birth and no number is used twice.
    Numbered,
    /// Programs can set it to an earlier time.
    Claimed,
}

/// The space on a file system, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Space {
    pub(crate) size: u64,
    /// What a user without special rights can still fill.
    pub(crate) free: u64,
    pub(crate) used: u64,
}

const DIRECTORY: OFlags = OFlags::DIRECTORY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

pub(crate) fn open(path: &std::path::Path) -> Result<OwnedFd> {
    openat(CWD, path, DIRECTORY, Mode::empty())
}

/// Opens a directory below `root`, however long its path is.
pub(crate) fn open_below(root: impl AsFd, path: &[u8]) -> Result<OwnedFd> {
    // Below the longest path that macOS takes, and Linux takes more.
    const LONGEST: usize = 1000;
    let flags = DIRECTORY | OFlags::NOFOLLOW;
    if path.is_empty() {
        return openat(root, c".", flags, Mode::empty());
    }
    let mut rest = path;
    let mut at: Option<OwnedFd> = None;
    loop {
        let (step, remaining) = match rest {
            long if long.len() > LONGEST => {
                match long[..LONGEST].iter().rposition(|&byte| byte == b'/') {
                    Some(end) => (&long[..end], &long[end + 1..]),
                    None => (long, &[][..]),
                }
            }
            short => (short, &[][..]),
        };
        let next = match &at {
            Some(directory) => openat(directory, step, flags, Mode::empty())?,
            None => openat(&root, step, flags, Mode::empty())?,
        };
        if remaining.is_empty() {
            return Ok(next);
        }
        rest = remaining;
        at = Some(next);
    }
}

/// Seconds and nanoseconds since 1970 as one number, which holds until 2262.
fn moment(seconds: i64, nanoseconds: i64) -> Moment {
    seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(nanoseconds)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use super::*;

    fn found(path: &Path, device: u64) -> AllDeleted {
        Disk::new(path, open(path).unwrap().as_fd()).deleted(device)
    }

    #[test]
    fn finds_a_deleted_file_that_is_open() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&vec![1; 300_000]).unwrap();
        file.sync_all().unwrap();
        let _again = file.try_clone().unwrap();
        let about = file.metadata().unwrap();
        let ours = |deleted: &AllDeleted| {
            let ours = deleted
                .files
                .iter()
                .filter(|file| file.process == std::process::id());
            ours.filter(|file| file.bytes == about.blocks() * 512)
                .count()
        };
        assert_eq!(ours(&found(&std::env::temp_dir(), about.dev())), 1);
        assert_eq!(ours(&found(Path::new("/dev"), about.dev() + 1)), 0);
    }

    #[test]
    fn a_file_that_is_only_called_deleted_is_not() {
        let tree = tempfile::tempdir().unwrap();
        let path = tree.path().join("a (deleted)");
        std::fs::write(&path, vec![1; 700_000]).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let about = file.metadata().unwrap();
        let bytes = about.blocks() * 512;
        let found = found(tree.path(), about.dev()).files;
        let is_ours = |file: &Deleted| file.process == std::process::id() && file.bytes == bytes;
        assert!(!found.iter().any(is_ours));
    }

    #[test]
    fn says_when_it_may_not_ask_every_process() {
        // The first process belongs to root.
        let all = found(Path::new("/"), 0);
        assert_eq!(all.is_complete, rustix::process::geteuid().is_root());
    }

    #[test]
    fn a_file_that_several_processes_have_open_counts_once() {
        let file = |process, bytes| Deleted {
            process,
            program: Vec::new(),
            bytes,
        };
        let open = vec![(1, file(9, 10)), (2, file(9, 30)), (1, file(4, 10))];
        let all = AllDeleted::new(open, true);
        assert_eq!(all.files, [file(9, 30), file(4, 10)]);
        assert_eq!(all.bytes(), 40);
    }

    #[test]
    fn follows_no_symbolic_link() {
        let tree = tempfile::tempdir().unwrap();
        std::fs::create_dir(tree.path().join("a")).unwrap();
        std::os::unix::fs::symlink("a", tree.path().join("link")).unwrap();
        let root = open(tree.path()).unwrap();
        assert!(open_below(&root, b"a").is_ok());
        assert!(open_below(&root, b"link").is_err());
    }

    #[test]
    fn a_moment_is_in_nanoseconds() {
        assert_eq!(moment(1, 5), 1_000_000_005);
        assert_eq!(moment(-1, 5), -999_999_995);
        assert_eq!(moment(i64::MAX, 5), Moment::MAX);
    }
}
