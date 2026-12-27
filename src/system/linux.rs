use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use rustix::fs::{AtFlags, FileType, RawDir, Statx, StatxFlags, StatxTimestamp, fstatvfs, statx};
use rustix::io::{Errno, Result};

use super::{AllDeleted, Births, Deleted, Entry, Kind, Other, Space, moment};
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
    id: u64,
    /// The mount that this one lies on.
    parent: u64,
    /// The number of the file system. On btrfs its volumes share it, and the
    /// numbers of their files differ.
    device: u64,
    /// What part of the file system is mounted.
    root: Vec<u8>,
    point: Vec<u8>,
    kind: Vec<u8>,
    /// The device of a disk, by its name.
    source: Vec<u8>,
    options: Vec<u8>,
}

/// The file system that is scanned.
#[derive(Debug, Default)]
pub(crate) struct Disk {
    /// The one that the scanned path is on.
    mount: Option<Mount>,
    /// The mounts that lie on it below the scanned path, relative to that.
    below: HashMap<Vec<u8>, Mount>,
    /// The directories that have one of them in it.
    parents: HashSet<Vec<u8>>,
    /// Whether the scanned path is where it is mounted.
    is_mount: bool,
    /// Where other volumes of the same file system are mounted.
    volumes: Vec<Vec<u8>>,
    id: Option<Vec<u8>>,
}

impl Disk {
    pub(crate) fn new(path: &Path, directory: BorrowedFd<'_>) -> Self {
        // Without the list the device of a directory still tells other disks.
        let table = std::fs::read(MOUNTS).unwrap_or_default();
        let home = Path::new("/proc/self");
        let id = about(home, directory.as_raw_fd().to_string().as_ref(), "mnt_id:")
            .and_then(|id| id.parse().ok());
        let mut disk = Self::with(path.as_os_str().as_bytes(), mounts(&table), id);
        disk.id = disk
            .mount
            .as_ref()
            .and_then(|mount| id_of(mount, directory));
        disk
    }

    /// `id` is that of the mount, when the kernel told it.
    fn with(path: &[u8], mounts: Vec<Mount>, id: Option<u64>) -> Self {
        let covers = |mount: &&Mount| mount.point == path || relative(&mount.point, path).is_some();
        let mount = match id {
            Some(id) => mounts.iter().find(|mount| mount.id == id),
            // The last mount on a place is the one that is seen.
            None => mounts
                .iter()
                .filter(covers)
                .max_by_key(|mount| mount.point.len()),
        };
        let mount = mount.cloned();
        let is_volume = |other: &&Mount| {
            mount.as_ref().is_some_and(|mount| {
                mount.kind == b"btrfs" && mount.device == other.device && mount.root != other.root
            })
        };
        let volumes = mounts
            .iter()
            .filter(is_volume)
            .map(|other| other.point.clone())
            .collect();
        // What lies on another mount is hidden by it, or is part of it.
        let lies_here = |other: &Mount| {
            mount
                .as_ref()
                .is_none_or(|mount| other.parent == mount.id && other.id != mount.id)
        };
        let below: HashMap<_, _> = mounts
            .into_iter()
            .filter(lies_here)
            .filter_map(|other| Some((relative(path, &other.point)?.to_vec(), other)))
            .collect();
        Self {
            parents: below.keys().map(|path| parent(path).to_vec()).collect(),
            below,
            is_mount: mount.as_ref().is_some_and(|mount| mount.point == path),
            mount,
            volumes,
            id: None,
        }
    }

    fn is(&self, kind: &[u8]) -> bool {
        self.mount.as_ref().is_some_and(|mount| mount.kind == kind)
    }

    /// Whether what the file system uses can be held against the scanned path.
    pub(crate) fn has_account(&self) -> bool {
        let is_all = self.mount.as_ref().is_some_and(|mount| mount.root == b"/");
        self.is_mount && (self.is(b"btrfs") || is_all && !self.is(b"overlay"))
    }

    /// Whether the scanned path holds all files of its file system, apart from
    /// the places that the scan finds.
    pub(crate) fn is_whole(&self) -> bool {
        let is_all = self.mount.as_ref().is_some_and(|mount| mount.root == b"/");
        self.has_account() && is_all && self.volumes.is_empty()
    }

    /// Where other volumes of this disk are mounted.
    pub(crate) fn volumes(&self) -> &[Vec<u8>] {
        &self.volumes
    }

    /// What the mount at a path below the scanned one is.
    pub(crate) fn other(&self, path: &[u8]) -> Other {
        let Some(other) = self.below.get(path) else {
            // Only btrfs has other volumes without a mount.
            return if self.is(b"btrfs") {
                Other::SameDisk
            } else {
                Other::Disk
            };
        };
        if self
            .mount
            .as_ref()
            .is_some_and(|mount| mount.device == other.device)
        {
            Other::SameDisk
        } else if NOT_A_DISK.contains(&&other.kind[..])
            || ALSO_NOT_A_DISK.contains(&&other.kind[..])
        {
            Other::NoDisk
        } else {
            Other::Disk
        }
    }

    /// Whether the sizes of files are from before they were compressed.
    pub(crate) fn hides_compression(&self) -> bool {
        let is_option = |option: &[u8]| option.starts_with(b"compress");
        self.is(b"btrfs")
            && self
                .mount
                .as_ref()
                .is_some_and(|mount| mount.options.split(|&byte| byte == b',').any(is_option))
    }

    #[cfg(test)]
    pub(crate) fn set_id(&mut self, id: Option<&str>) {
        self.id = id.map(|id| id.as_bytes().to_vec());
    }

    /// What tells this disk from every other, when the system knows it.
    pub(crate) fn id(&self) -> Option<&[u8]> {
        self.id.as_deref()
    }

    pub(crate) fn births(&self) -> Births {
        let sets = |mount: &Mount| SETS_BIRTHS.iter().any(|kind| mount.kind.starts_with(kind));
        if self.mount.as_ref().is_none_or(sets) {
            Births::Claimed
        } else {
            Births::Exact
        }
    }

    #[expect(clippy::unused_self, reason = "macOS has the same call")]
    pub(crate) fn birth(&self, directory: BorrowedFd<'_>) -> Option<Moment> {
        let stat = statx(directory, c"", AtFlags::EMPTY_PATH, StatxFlags::BTIME).ok()?;
        birth(&stat)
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
}

/// The identifier that was written when the file system was made.
fn id_of(mount: &Mount, directory: BorrowedFd<'_>) -> Option<Vec<u8>> {
    if mount.kind.starts_with(b"ext") {
        // Made from the identifier, and there without the help of anything else.
        let id = fstatvfs(directory).ok()?.f_fsid;
        return (id != 0).then(|| format!("{id:016x}").into_bytes());
    }
    let device = if mount.kind == b"btrfs" {
        // It can span several disks, and its own number belongs to none.
        rustix::fs::stat(OsStr::from_bytes(&mount.source))
            .ok()?
            .st_rdev
    } else {
        mount.device
    };
    let links = std::fs::read_dir("/dev/disk/by-uuid").ok()?;
    links.flatten().find_map(|link| {
        let disk = rustix::fs::stat(link.path()).ok()?;
        (disk.st_rdev == device).then(|| link.file_name().as_bytes().to_vec())
    })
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
        let number = |field: &[u8]| std::str::from_utf8(field).ok()?.parse::<u64>().ok();
        let id = number(fields.next()?)?;
        let parent = number(fields.next()?)?;
        let device = std::str::from_utf8(fields.next()?).ok()?;
        let (major, minor) = device.split_once(':')?;
        let device = rustix::fs::makedev(major.parse().ok()?, minor.parse().ok()?);
        let root = unescape(fields.next()?);
        let point = unescape(fields.next()?);
        let mut last = fields.skip_while(|field| field != b"-").skip(1);
        let kind = last.next()?.to_vec();
        let source = unescape(last.next().unwrap_or_default());
        let options = last.next().unwrap_or_default().to_vec();
        Some(Mount {
            id,
            parent,
            device,
            root,
            point,
            kind,
            source,
            options,
        })
    };
    table
        .split(|&byte| byte == b'\n')
        .filter_map(line)
        .collect()
}

/// What the kernel says about an open file of a process.
fn about(process: &Path, descriptor: &OsStr, what: &str) -> Option<String> {
    let text = std::fs::read_to_string(process.join("fdinfo").join(descriptor)).ok()?;
    let line = text.lines().find_map(|line| line.strip_prefix(what))?;
    Some(line.trim().to_owned())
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
            if has_mounts && disk.below.contains_key(&join(path, name.to_bytes())) {
                // Asking for more would ask the file system that is mounted here,
                // which may never answer.
                show(&Entry::mount(name.to_bytes(), entry.file_type().is_dir()));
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
            show(&Entry {
                name,
                kind: match FileType::from_raw_mode(stat.stx_mode.into()) {
                    FileType::Directory => Kind::Directory,
                    _ => Kind::File,
                },
                is_mount: false,
                device: rustix::fs::makedev(stat.stx_dev_major, stat.stx_dev_minor),
                inode: stat.stx_ino,
                names: stat.stx_nlink,
                bytes: stat.stx_blocks.saturating_mul(512),
                can_share: false,
                born: birth(&stat),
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

/// Some file systems say 1970 when they do not know.
fn birth(stat: &Statx) -> Option<Moment> {
    let has_birth = stat.stx_mask & StatxFlags::BTIME.bits() != 0;
    has_birth
        .then(|| time(&stat.stx_btime))
        .filter(|&born| born > 0)
}

/// How much of a file other files share. Linux tells it only extent by extent.
pub(crate) fn shared_bytes(_directory: BorrowedFd<'_>, _entry: &Entry<'_>) -> u64 {
    0
}

impl Disk {
    /// Finds the files on this disk that are deleted and still in use.
    pub(crate) fn deleted(&self, device: u64) -> AllDeleted {
        let mut all = AllDeleted::default();
        let Some(mount) = &self.mount else {
            return all;
        };
        let mut search = Search {
            number: mount.device,
            device,
            mounts: mounts(&std::fs::read(MOUNTS).unwrap_or_default()),
            layers: HashMap::new(),
        };
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return all;
        };
        let mut open = Vec::new();
        all.is_complete = true;
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(process) = name.to_str().and_then(|name| name.parse().ok()) {
                all.is_complete &= search.process(&entry.path(), process, &mut open);
            }
        }
        all = AllDeleted::new(open, all.is_complete);
        all.unknown = loops();
        all
    }
}

struct Search {
    /// The number of the file system, and that of the files on it.
    number: u64,
    device: u64,
    /// The mounts that this program sees.
    mounts: Vec<Mount>,
    /// Which file systems of containers write to it.
    layers: HashMap<u64, bool>,
}

const DELETED: &[u8] = b" (deleted)";

impl Search {
    /// Returns whether the process could be asked everything.
    fn process(&mut self, home: &Path, process: u32, open: &mut Vec<(u64, Deleted)>) -> bool {
        // A process that has just ended has nothing open.
        let may_ask = |error: &std::io::Error| error.kind() != std::io::ErrorKind::PermissionDenied;
        let descriptors = match std::fs::read_dir(home.join("fd")) {
            Ok(descriptors) => descriptors,
            Err(error) => return may_ask(&error),
        };
        let mut found = Vec::new();
        let mut is_complete = true;
        let mut table = None;
        for descriptor in descriptors.flatten() {
            let path = descriptor.path();
            let target = std::fs::read_link(&path).unwrap_or_default();
            if !target.as_os_str().as_bytes().ends_with(DELETED) {
                continue;
            }
            // The file system is known before the file is touched, because one
            // that does not answer would hold everything up.
            let table = table.get_or_insert_with(|| {
                mounts(&std::fs::read(home.join("mountinfo")).unwrap_or_default())
            });
            let id = about(home, &descriptor.file_name(), "mnt_id:");
            let id = id.and_then(|id| id.parse::<u64>().ok());
            // A service with mounts of its own can hold a file that was opened
            // before it got them, so its list does not have to know the mount.
            let is_it = |mount: &&Mount| Some(mount.id) == id;
            let own = self.mounts.iter().find(is_it);
            let Some(mount) = table.iter().find(is_it).or(own).cloned() else {
                is_complete &= is_memory(target.as_os_str().as_bytes());
                continue;
            };
            let is_here = mount.device == self.number
                || mount.kind == b"overlay"
                    && self.lies_here(&mount)
                    && is_written(home, &descriptor.file_name());
            if is_here {
                found.extend(rustix::fs::stat(&path));
            }
        }
        let maps = std::fs::read(home.join("maps")).unwrap_or_else(|error| {
            is_complete &= may_ask(&error);
            Vec::new()
        });
        for range in mapped(&maps, self.number) {
            match rustix::fs::stat(home.join("map_files").join(range)) {
                Ok(file) => found.push(file),
                Err(error) => is_complete &= may_ask(&error.into()),
            }
        }
        for file in found {
            let is_file = FileType::from_raw_mode(file.st_mode) == FileType::RegularFile;
            if is_file && file.st_nlink == 0 {
                let program = std::fs::read(home.join("comm")).unwrap_or_default();
                let program = program.strip_suffix(b"\n").unwrap_or(&program).to_vec();
                let bytes = u64::try_from(file.st_blocks)
                    .unwrap_or(0)
                    .saturating_mul(512);
                // The inodes of two containers can be the same.
                let key = file.st_ino ^ file.st_dev.rotate_left(32);
                open.push((
                    key,
                    Deleted {
                        process,
                        program,
                        bytes,
                    },
                ));
            }
        }
        is_complete
    }

    /// Whether what a container writes ends up on the disk.
    fn lies_here(&mut self, layers: &Mount) -> bool {
        *self.layers.entry(layers.device).or_insert_with(|| {
            upper(&layers.options).is_some_and(|upper| {
                rustix::fs::stat(OsStr::from_bytes(&upper))
                    .is_ok_and(|upper| upper.st_dev == self.device)
            })
        })
    }
}

/// Whether a file without a known mount is one that the kernel keeps in memory,
/// by the names that it gives them.
fn is_memory(target: &[u8]) -> bool {
    const NAMES: [&[u8]; 6] = [
        b"/memfd:",
        b"/SYSV",
        b"/dev/zero",
        b"/[",
        b"/drm mm object",
        b"/i915",
    ];
    NAMES.iter().any(|name| target.starts_with(name))
}

/// The places in memory where a process has a deleted file of a file system.
fn mapped(maps: &[u8], number: u64) -> Vec<&OsStr> {
    maps.split(|&byte| byte == b'\n')
        .filter_map(|line| {
            let mut fields = line.strip_suffix(DELETED)?.split(|&byte| byte == b' ');
            let range = fields.next()?;
            let (major, minor) = std::str::from_utf8(fields.nth(2)?).ok()?.split_once(':')?;
            let part = |digits| u32::from_str_radix(digits, 16).ok();
            let device = rustix::fs::makedev(part(major)?, part(minor)?);
            (device == number).then(|| OsStr::from_bytes(range))
        })
        .collect()
}

/// Deleted files that a loop device holds. The kernel tells their old names and
/// not what they take.
fn loops() -> Vec<Vec<u8>> {
    let devices = std::fs::read_dir("/sys/block")
        .into_iter()
        .flatten()
        .flatten();
    let mut files: Vec<_> = devices
        .filter_map(|device| std::fs::read(device.path().join("loop/backing_file")).ok())
        .filter_map(|file| {
            let file = file.strip_suffix(b"\n").unwrap_or(&file);
            file.strip_suffix(DELETED).map(<[u8]>::to_vec)
        })
        .collect();
    files.sort();
    files
}

/// The directory that takes the changes to an overlay.
fn upper(options: &[u8]) -> Option<Vec<u8>> {
    let mut options = options.split(|&byte| byte == b',');
    options
        .find_map(|option| option.strip_prefix(b"upperdir="))
        .map(unescape)
}

/// Whether a file is open for writing. In a container only such a file is surely
/// not one of its image, which stays on the disk whatever the container deletes.
fn is_written(process: &Path, descriptor: &OsStr) -> bool {
    const ACCESS: u32 = 0o3;
    about(process, descriptor, "flags:")
        .and_then(|flags| u32::from_str_radix(&flags, 8).ok())
        .is_some_and(|flags| flags & ACCESS != 0)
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
        Disk::with(path, mounts(TABLE), None)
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
    fn a_mount_that_another_one_hides_is_not_there() {
        let table = b"1 0 8:1 / / rw - ext4 a rw
2 1 0:9 / /p/q rw - tmpfs b rw
3 1 8:2 / /p rw - ext4 c rw
";
        let disk = Disk::with(b"/p", mounts(table), Some(3));
        assert!(disk.below.is_empty() && disk.has_account());
    }

    #[test]
    fn finds_where_a_container_writes() {
        let options = b"rw,lowerdir=/a,upperdir=/var/x\\040y/diff,workdir=/w";
        assert_eq!(upper(options).unwrap(), b"/var/x y/diff");
        assert_eq!(upper(b"rw,lowerdir=/a"), None);
    }

    #[test]
    fn finds_deleted_files_that_are_only_in_memory() {
        let maps = b"7f00-7f10 r--s 00000000 08:11 12 /srv/a b (deleted)
7f20-7f30 r--s 00000000 08:11 13 /srv/c
7f40-7f50 rw-s 00000000 00:01 14 /dev/zero (deleted)
7f60-7f70 rw-p 00000000 00:00 0
";
        assert_eq!(mapped(maps, rustix::fs::makedev(8, 17)), ["7f00-7f10"]);
    }

    #[test]
    fn a_file_on_an_unknown_mount_is_only_passed_over_when_it_is_memory() {
        assert!(is_memory(b"/memfd:wayland (deleted)"));
        assert!(!is_memory(b"/var/log/app.log (deleted)"));
    }

    #[test]
    fn knows_which_files_a_process_writes_to() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let read = std::fs::File::open(file.path()).unwrap();
        let home = Path::new("/proc/self");
        let writes = |file: &std::fs::File| is_written(home, file.as_raw_fd().to_string().as_ref());
        assert!(writes(file.as_file()));
        assert!(!writes(&read));
    }

    #[test]
    fn knows_which_mounts_are_disks() {
        let root = disk(b"/");
        for (path, other) in [
            (&b"home"[..], Other::Disk),
            (b"mnt/again", Other::SameDisk),
            (b"proc", Other::NoDisk),
            (b"layers", Other::NoDisk),
            (b"appeared", Other::Disk),
        ] {
            assert_eq!(root.other(path), other);
        }
        assert_eq!(disk(b"/pool").other(b"volume"), Other::SameDisk);
    }

    #[test]
    fn a_volume_of_btrfs_is_not_the_whole_disk() {
        let table = b"1 0 0:30 /root / rw - btrfs /dev/a rw
2 1 0:30 /home /home rw - btrfs /dev/a rw,compress=zstd:1
3 1 0:31 / /pool rw - btrfs /dev/b rw
";
        let disk = |path: &[u8]| Disk::with(path, mounts(table), None);
        let root = disk(b"/");
        assert!(root.has_account() && !root.is_whole() && !root.hides_compression());
        assert_eq!(root.volumes(), [b"/home"]);
        assert_eq!(root.other(b"home"), Other::SameDisk);
        assert_eq!(root.other(b"pool"), Other::Disk);
        assert!(disk(b"/pool").is_whole());
        assert!(disk(b"/home").hides_compression());
    }

    #[test]
    fn knows_where_the_time_of_birth_can_be_false() {
        let table = b"1 0 8:1 / / rw - ext4 a rw\n2 1 0:9 / /mnt rw - fuse.sshfs b rw\n";
        let births = |path: &[u8]| Disk::with(path, mounts(table), None).births();
        assert_eq!(births(b"/srv"), Births::Exact);
        assert_eq!(births(b"/mnt"), Births::Claimed);
        assert_eq!(births(b"/mnt/a"), Births::Claimed);
    }

    #[test]
    fn knows_when_a_path_is_not_the_whole_disk() {
        for (path, is_whole) in [
            (&b"/home"[..], true),
            (b"/mnt/again", false),
            (b"/pool", false),
            (b"/layers", false),
            (b"/etc", false),
        ] {
            assert_eq!(disk(path).is_whole(), is_whole);
        }
    }
}
