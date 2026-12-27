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

pub(crate) use platform::{Disk, Lister};

/// One name in a directory.
#[derive(Debug, Clone)]
pub(crate) struct Entry<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) is_directory: bool,
    /// Whether something else is mounted on it.
    pub(crate) is_mount: bool,
    /// Whether its content is in the cloud, and reading it would download it.
    pub(crate) is_elsewhere: bool,
    pub(crate) device: u64,
    pub(crate) inode: u64,
    /// How many names the file has.
    pub(crate) names: u32,
    /// What it takes on the disk.
    pub(crate) bytes: u64,
    pub(crate) born: Option<Moment>,
    /// The last change of the content, as far as programs leave it alone.
    pub(crate) modified: Moment,
    /// The last change of anything. No program can set it.
    pub(crate) changed: Moment,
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
