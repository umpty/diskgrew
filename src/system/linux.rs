use std::collections::{HashMap, HashSet};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use rustix::fs::{AtFlags, FileType, RawDir, StatxFlags, StatxTimestamp, fstatvfs, statx};
use rustix::io::{Errno, Result};

use super::{Births, Entry, Space, moment};
use crate::tree::{Moment, join};

const MOUNTS: &str = "/proc/self/mountinfo";
/// File systems that keep nothing on a disk of their own.
const NOT_A_DISK: [&[u8]; 25] = [
    b"autofs",
    b"binfmt_misc",
    b"bpf",
    b"cgroup",
    b"cgroup2",
    b"configfs",
    b"debugfs",
    b"devpts",
    b"devtmpfs",
    b"efivarfs",
    b"fuse.gvfsd-fuse",
    b"fuse.lxcfs",
    b"fuse.portal",
    b"fusectl",
    b"hugetlbfs",
    b"mqueue",
    b"nsfs",
    b"overlay",
    b"proc",
    b"pstore",
    b"ramfs",
    b"securityfs",
    b"squashfs",
    b"sysfs",
    b"tmpfs",
];
const ALSO_NOT_A_DISK: [&[u8]; 3] = [b"rpc_pipefs", b"selinuxfs", b"tracefs"];

/// File systems where a program can set the time of birth, by the start of their
/// names.
const SETS_BIRTHS: [&[u8]; 7] = [
    b"9p",
    b"cifs",
    b"fuse",
    b"nfs",
    b"ntfs",
    b"smb",
    b"virtiofs",
];

/// A line of the list of mounts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    /// What part of the file system is mounted.
    root: Vec<u8>,
    point: Vec<u8>,
    kind: Vec<u8>,
}

/// The file system that is scanned.
#[derive(Debug, Default)]
pub(crate) struct Disk {
    /// The mounts below the scanned path, relative to it.
    below: HashMap<Vec<u8>, Mount>,
    /// The directories that have one of them in it.
    parents: HashSet<Vec<u8>>,
    is_whole: bool,
    has_exact_births: bool,
}

impl Disk {
    pub(crate) fn new(path: &Path, _directory: BorrowedFd<'_>) -> Self {
        // Without the list the device of a directory still tells other disks.
        let table = std::fs::read(MOUNTS).unwrap_or_default();
        Self::with(path.as_os_str().as_bytes(), mounts(&table))
    }

    fn with(path: &[u8], mounts: Vec<Mount>) -> Self {
        let mut disk = Self::default();
        let mut above = 0;
        for mount in mounts {
            if let Some(relative) = relative(path, &mount.point) {
                disk.below.insert(relative.to_vec(), mount);
            } else if (mount.point == path || relative(&mount.point, path).is_some())
                && mount.point.len() >= above
            {
                // The last mount on a place is the one that is seen.
                above = mount.point.len();
                disk.has_exact_births =
                    !SETS_BIRTHS.iter().any(|kind| mount.kind.starts_with(kind));
                disk.is_whole = mount.point == path
                    && (mount.kind == b"btrfs" || mount.root == b"/" && mount.kind != b"overlay");
            }
        }
        disk.parents = disk
            .below
            .keys()
            .map(|path| parent(path).to_vec())
            .collect();
        disk
    }

    /// Whether the scanned path holds all files of its file system.
    pub(crate) fn is_whole(&self) -> bool {
        self.is_whole
    }

    pub(crate) fn births(&self) -> Births {
        if self.has_exact_births {
            Births::Exact
        } else {
            Births::Claimed
        }
    }

    #[expect(clippy::unused_self, reason = "macOS has the same call")]
    pub(crate) fn birth(&self, directory: BorrowedFd<'_>) -> Option<Moment> {
        let stat = statx(directory, c"", AtFlags::EMPTY_PATH, StatxFlags::BTIME).ok()?;
        let has_birth = stat.stx_mask & StatxFlags::BTIME.bits() != 0;
        has_birth.then(|| time(&stat.stx_btime))
    }

    #[expect(clippy::unused_self, reason = "macOS has the same call")]
    pub(crate) fn space(&self, directory: BorrowedFd<'_>) -> Result<Space> {
        let space = fstatvfs(directory)?;
        let bytes = |blocks: u64| blocks.saturating_mul(space.f_frsize);
        Ok(Space {
            size: bytes(space.f_blocks),
            free: bytes(space.f_bavail),
            used: bytes(space.f_blocks.saturating_sub(space.f_bfree)),
        })
    }

    /// Whether the mount at a path below the scanned one is worth a word:
    /// another disk, and not a window on the kernel.
    pub(crate) fn is_worth_naming(&self, path: &[u8]) -> bool {
        self.below.get(path).is_none_or(|mount| {
            !NOT_A_DISK.contains(&&mount.kind[..]) && !ALSO_NOT_A_DISK.contains(&&mount.kind[..])
        })
    }
}

/// What `path` is below `root`, when it is.
fn relative<'a>(root: &[u8], path: &'a [u8]) -> Option<&'a [u8]> {
    let rest = path.strip_prefix(root)?;
    let rest = if root.ends_with(b"/") {
        rest
    } else {
        rest.strip_prefix(b"/")?
    };
    (!rest.is_empty()).then_some(rest)
}

fn parent(path: &[u8]) -> &[u8] {
    let end = path.iter().rposition(|&byte| byte == b'/').unwrap_or(0);
    &path[..end]
}

fn mounts(table: &[u8]) -> Vec<Mount> {
    let line = |line: &[u8]| {
        let mut fields = line.split(|&byte| byte == b' ');
        let root = unescape(fields.nth(3)?);
        let point = unescape(fields.next()?);
        let kind = fields.skip_while(|field| field != b"-").nth(1)?.to_vec();
        Some(Mount { root, point, kind })
    };
    table
        .split(|&byte| byte == b'\n')
        .filter_map(line)
        .collect()
}

/// The kernel writes spaces, tabs, line breaks and backslashes as three octal
/// digits.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut text = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        let digits = after.first_chunk::<3>().filter(|digits| {
            byte == b'\\' && matches!(digits, [b'0'..=b'3', b'0'..=b'7', b'0'..=b'7'])
        });
        text.push(match digits {
            Some(digits) => {
                rest = &after[3..];
                digits
                    .iter()
                    .fold(0, |value, digit| value * 8 + (digit - b'0'))
            }
            None => byte,
        });
    }
    text
}

/// Reads directories, one after the other.
pub(crate) struct Lister {
    buffer: Vec<MaybeUninit<u8>>,
}

impl Lister {
    pub(crate) fn new() -> Self {
        const BUFFER: usize = 1 << 16;
        Self {
            buffer: vec![MaybeUninit::uninit(); BUFFER],
        }
    }

    /// Shows every entry of an open directory. `path` is the one below the root.
    pub(crate) fn list(
        &mut self,
        disk: &Disk,
        directory: BorrowedFd<'_>,
        path: &[u8],
        mut show: impl FnMut(&Entry<'_>),
    ) -> Result<()> {
        let has_mounts = disk.parents.contains(path);
        let mut names = RawDir::new(directory, &mut self.buffer);
        while let Some(entry) = names.next() {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            let wanted = StatxFlags::BASIC_STATS | StatxFlags::BTIME;
            let flags = AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT;
            let stat = match statx(directory.as_fd(), name, flags, wanted) {
                Ok(stat) => stat,
                // Removed since the directory was read.
                Err(Errno::NOENT) => continue,
                Err(error) => return Err(error),
            };
            let name = name.to_bytes();
            let has_birth = stat.stx_mask & StatxFlags::BTIME.bits() != 0;
            show(&Entry {
                name,
                is_directory: FileType::from_raw_mode(stat.stx_mode.into()) == FileType::Directory,
                is_mount: has_mounts && disk.below.contains_key(&join(path, name)),
                is_elsewhere: false,
                device: rustix::fs::makedev(stat.stx_dev_major, stat.stx_dev_minor),
                inode: stat.stx_ino,
                names: stat.stx_nlink,
                bytes: stat.stx_blocks.saturating_mul(512),
                born: has_birth.then(|| time(&stat.stx_btime)),
                modified: time(&stat.stx_mtime),
                changed: time(&stat.stx_ctime),
            });
        }
        Ok(())
    }
}

fn time(time: &StatxTimestamp) -> Moment {
    moment(time.tv_sec, time.tv_nsec.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &[u8] = b"\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
23 22 0:5 / /proc rw - proc proc rw
24 22 8:2 / /home rw shared:2 - ext4 /dev/sda2 rw
25 24 8:3 / /home/a\\040b\\134 rw - xfs /dev/sda3 rw
26 22 8:1 /srv/x /mnt/again rw - ext4 /dev/sda1 rw
27 22 0:40 /@ /pool rw - btrfs /dev/sdb rw
28 22 0:41 / /layers rw - overlay overlay rw
broken line
";

    fn disk(path: &[u8]) -> Disk {
        Disk::with(path, mounts(TABLE))
    }

    #[test]
    fn knows_the_mounts_below_a_path() {
        let root = disk(b"/");
        assert!(root.is_whole());
        assert!(root.below.contains_key(&b"mnt/again"[..]));
        assert!(root.parents.contains(&b""[..]) && root.parents.contains(&b"mnt"[..]));
        let home = disk(b"/home");
        assert_eq!(home.below.keys().collect::<Vec<_>>(), [b"a b\\"]);
        assert!(disk(b"/pro").below.is_empty());
    }

    #[test]
    fn knows_which_mounts_are_disks() {
        let root = disk(b"/");
        for (path, is_disk) in [
            (&b"home"[..], true),
            (b"mnt/again", true),
            (b"proc", false),
            (b"layers", false),
            (b"a/subvolume", true),
        ] {
            assert_eq!(root.is_worth_naming(path), is_disk);
        }
    }

    #[test]
    fn knows_where_the_time_of_birth_can_be_false() {
        let table = b"1 0 8:1 / / rw - ext4 a rw\n2 1 0:9 / /mnt rw - fuse.sshfs b rw\n";
        let births = |path: &[u8]| Disk::with(path, mounts(table)).births();
        assert_eq!(births(b"/srv"), Births::Exact);
        assert_eq!(births(b"/mnt"), Births::Claimed);
        assert_eq!(births(b"/mnt/a"), Births::Claimed);
    }

    #[test]
    fn knows_when_a_path_is_not_the_whole_disk() {
        for (path, is_whole) in [
            (&b"/home"[..], true),
            (b"/mnt/again", false),
            (b"/pool", true),
            (b"/layers", false),
            (b"/etc", false),
        ] {
            assert_eq!(disk(path).is_whole(), is_whole);
        }
    }
}
