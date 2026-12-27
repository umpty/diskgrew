use std::ffi::CString;
use std::os::fd::BorrowedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use rustix::fs::{FileType, fstat, fstatfs};
use rustix::io::{Errno, Result};

use super::{AllDeleted, Births, Deleted, Entry, Kind, Other, Space, moment};
use crate::tree::Moment;

#[path = "calls.rs"]
#[expect(unsafe_code, reason = "calls of macOS that no library wraps")]
mod calls;

/// The file system that is scanned.
#[derive(Debug)]
pub(crate) struct Disk {
    is_whole: bool,
    births: Births,
    id: Option<Vec<u8>>,
}

impl Disk {
    pub(crate) fn new(path: &Path, directory: BorrowedFd<'_>) -> Self {
        let system = fstatfs(directory);
        let is = |field: &[i8], value: &[u8]| text(field) == value;
        let path = path.as_os_str().as_bytes();
        Self {
            is_whole: system.is_ok_and(|system| is(&system.f_mntonname, path)),
            births: if system.is_ok_and(|system| is(&system.f_fstypename, b"apfs")) {
                Births::Numbered
            } else {
                Births::Claimed
            },
            id: system.ok().and_then(|system| {
                let mount = CString::new(text(&system.f_mntonname)).ok()?;
                calls::id_of_volume(&mount)
            }),
        }
    }

    /// Whether what the file system uses can be held against the scanned path.
    pub(crate) fn has_account(&self) -> bool {
        self.is_whole
    }

    /// Whether the scanned path holds all files of its file system.
    pub(crate) fn is_whole(&self) -> bool {
        self.is_whole
    }

    #[expect(clippy::unused_self, reason = "Linux has the same call")]
    pub(crate) fn volumes(&self) -> &[Vec<u8>] {
        &[]
    }

    #[expect(clippy::unused_self, reason = "Linux has the same call")]
    pub(crate) fn other(&self, _path: &[u8]) -> Other {
        Other::Disk
    }

    #[expect(clippy::unused_self, reason = "Linux has the same call")]
    pub(crate) fn hides_compression(&self) -> bool {
        false
    }

    #[cfg(test)]
    pub(crate) fn set_id(&mut self, id: Option<&str>) {
        self.id = id.map(|id| id.as_bytes().to_vec());
    }

    /// What tells this disk from every other, when the system knows it.
    pub(crate) fn id(&self) -> Option<&[u8]> {
        self.id.as_deref()
    }

    #[expect(clippy::unused_self, reason = "Linux has the same call")]
    pub(crate) fn deleted(&self, device: u64) -> AllDeleted {
        // Asking about an open file asks its file system, and one that does not
        // answer would hold the program up.
        if calls::mounts()
            .iter()
            .any(|mount| is_share(mount.f_flags, &text(&mount.f_fstypename)))
        {
            return AllDeleted::unasked();
        }
        deleted(device)
    }

    pub(crate) fn births(&self) -> Births {
        self.births
    }

    #[expect(clippy::unused_self, reason = "Linux has the same call")]
    pub(crate) fn birth(&self, directory: BorrowedFd<'_>) -> Option<Moment> {
        let stat = fstat(directory).ok()?;
        known(moment(stat.st_birthtime, stat.st_birthtime_nsec))
    }

    #[expect(clippy::unused_self, reason = "Linux has the same call")]
    pub(crate) fn space(&self, directory: BorrowedFd<'_>) -> Result<Space> {
        let system = fstatfs(directory)?;
        let bytes = |blocks: u64| blocks.saturating_mul(system.f_bsize.into());
        let mount = CString::new(text(&system.f_mntonname)).unwrap_or_default();
        Ok(Space {
            size: bytes(system.f_blocks),
            free: bytes(system.f_bavail),
            // The volumes of a disk share its free space, so what is not free
            // is not what this one uses.
            used: calls::used_by_volume(&mount)
                .unwrap_or_else(|| bytes(system.f_blocks.saturating_sub(system.f_bfree))),
        })
    }
}

/// Whether a file system is somewhere else. The one that mounts others when they
/// are needed only looks like that.
fn is_share(flags: u32, kind: &[u8]) -> bool {
    flags & libc::MNT_LOCAL.unsigned_abs() == 0 && kind != b"autofs"
}

/// Some file systems say 1970 when they do not know.
fn known(born: Moment) -> Option<Moment> {
    Some(born).filter(|&born| born > 0)
}

/// The bytes of a field before its first zero.
fn text(field: &[i8]) -> Vec<u8> {
    let bytes = field.iter().map(|byte| byte.cast_unsigned());
    bytes.take_while(|&byte| byte != 0).collect()
}

/// Reads directories, one after the other.
pub(crate) struct Lister {
    buffer: Vec<u8>,
}

impl Lister {
    pub(crate) fn new() -> Self {
        const BUFFER: usize = 1 << 17;
        Self {
            buffer: vec![0; BUFFER],
        }
    }

    /// Shows every entry of an open directory. `path` is the one below the root.
    pub(crate) fn list(
        &mut self,
        _disk: &Disk,
        directory: BorrowedFd<'_>,
        _path: &[u8],
        mut show: impl FnMut(&Entry<'_>),
    ) -> Result<()> {
        loop {
            let count = calls::entries(directory, &mut self.buffer)?;
            if count == 0 {
                return Ok(());
            }
            let mut rest = &self.buffer[..];
            for _ in 0..count {
                let length = Fields(rest).number().ok_or(Errno::IO)?;
                let length = usize::try_from(length).unwrap_or(usize::MAX);
                let (record, after) = rest.split_at_checked(length).ok_or(Errno::IO)?;
                rest = after;
                match entry(record).ok_or(Errno::IO)? {
                    Ok(entry) => show(&entry),
                    // Removed since the directory was read.
                    Err(Errno::NOENT) => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }
}

/// Takes the parts of a record one by one. Every part starts at a multiple of 4.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn bytes<const LENGTH: usize>(&mut self) -> Option<[u8; LENGTH]> {
        let (bytes, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*bytes)
    }

    fn number(&mut self) -> Option<u32> {
        self.bytes().map(u32::from_ne_bytes)
    }

    fn long(&mut self) -> Option<u64> {
        self.bytes().map(u64::from_ne_bytes)
    }

    fn time(&mut self) -> Option<Moment> {
        let seconds = self.bytes().map(i64::from_ne_bytes)?;
        let nanoseconds = self.bytes().map(i64::from_ne_bytes)?;
        Some(moment(seconds, nanoseconds))
    }

    /// A name is stored behind the fixed parts, and its place counts from here.
    fn name(&mut self) -> Option<&'a [u8]> {
        let here = self.0;
        let place = usize::try_from(self.number()?).ok()?;
        let length = usize::try_from(self.number()?).ok()?;
        let name = here.get(place..place.checked_add(length)?)?;
        name.split(|&byte| byte == 0).next()
    }
}

/// Reads one record. The outer answer is empty when it makes no sense.
fn entry(record: &[u8]) -> Option<Result<Entry<'_>>> {
    let mut fields = Fields(record);
    let _length = fields.number()?;
    let common = fields.number()?;
    let _volume = fields.number()?;
    let of_directory = fields.number()?;
    let of_file = fields.number()?;
    let extended = fields.number()?;
    if common & calls::ERROR != 0 {
        let error = i32::try_from(fields.number()?).ok()?;
        if error != 0 {
            return Some(Err(Errno::from_raw_os_error(error)));
        }
    }
    let name = fields.name()?;
    if common & calls::ALWAYS != calls::ALWAYS {
        return None;
    }
    let device = fields.number()?;
    let is_directory = fields.number()? == calls::DIRECTORY;
    let born = fields.time()?;
    let modified = fields.time()?;
    let changed = fields.time()?;
    let flags = fields.number()?;
    let inode = fields.long()?;
    let mut entry = Entry {
        name,
        kind: match (is_directory, flags & calls::DATALESS != 0) {
            (true, false) => Kind::Directory,
            (true, true) => Kind::CloudDirectory,
            (false, _) => Kind::File,
        },
        is_mount: false,
        device: device.into(),
        inode,
        names: 1,
        bytes: 0,
        can_share: false,
        born: known(born),
        modified,
        changed,
    };
    if is_directory {
        if of_directory & calls::MOUNT_STATUS != 0 {
            entry.is_mount = fields.number()? & calls::IS_MOUNT_POINT != 0;
        }
        if of_directory & calls::DIRECTORY_SIZE != 0 {
            entry.bytes = fields.long()?;
        }
    } else {
        if of_file & calls::NAMES != 0 {
            entry.names = fields.number()?;
        }
        if of_file & calls::FILE_SIZE != 0 {
            entry.bytes = fields.long()?;
        }
        if extended & calls::EXTENDED_FLAGS != 0 {
            entry.can_share = fields.long()? & calls::MAY_SHARE_BLOCKS != 0;
        }
    }
    Some(Ok(entry))
}

/// How much of a file other files share, so that its removal does not free it.
pub(crate) fn shared_bytes(directory: BorrowedFd<'_>, entry: &Entry<'_>) -> u64 {
    let private = CString::new(entry.name).ok();
    let private = private.and_then(|name| calls::private_bytes(directory, &name));
    private.map_or(0, |private| entry.bytes.saturating_sub(private))
}

/// Finds the files on a disk that are deleted and still open.
fn deleted(device: u64) -> AllDeleted {
    let mut open = Vec::new();
    let mut is_complete = true;
    for number in calls::processes() {
        let descriptors = match calls::open_files(number) {
            Ok(descriptors) => descriptors,
            Err(error) => {
                is_complete &= error != Errno::PERM;
                continue;
            }
        };
        for descriptor in descriptors {
            let Some(file) = calls::open_file(number, descriptor) else {
                continue;
            };
            let is_file = FileType::from_raw_mode(file.vst_mode) == FileType::RegularFile;
            if is_file && file.vst_nlink == 0 && u64::from(file.vst_dev) == device {
                let deleted = Deleted {
                    process: number.unsigned_abs(),
                    program: calls::program(number),
                    bytes: u64::try_from(file.vst_blocks)
                        .unwrap_or(0)
                        .saturating_mul(512),
                };
                open.push((file.vst_ino, deleted));
            }
        }
    }
    AllDeleted::new(open, is_complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record as the system writes it, with the name at the end.
    fn record(common: u32, error: u32, kind: u32, flags: u32) -> Vec<u8> {
        let mut parts = vec![common, 0, calls::MOUNT_STATUS, calls::NAMES, 0, error];
        let place = 8 + 4 + 4 + 48 + 4 + 8 + 4;
        parts.extend([place, 5, 7, kind]);
        parts.extend([1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0]);
        parts.extend([flags, 99, 0, 1]);
        let mut record: Vec<u8> = parts.iter().flat_map(|part| part.to_ne_bytes()).collect();
        record.extend(b"name\0");
        let length = u32::try_from(record.len() + 4).unwrap();
        [&length.to_ne_bytes()[..], &record].concat()
    }

    const COMMON: u32 = calls::ALWAYS | calls::ERROR;

    #[test]
    fn knows_the_shares() {
        assert!(is_share(0, b"smbfs"));
        assert!(!is_share(0, b"autofs"));
        assert!(!is_share(libc::MNT_LOCAL.unsigned_abs(), b"apfs"));
        let mounts = calls::mounts();
        let is_root = |mount: &&libc::statfs| text(&mount.f_mntonname) == b"/";
        let root = mounts.iter().find(is_root).unwrap();
        assert!(!is_share(root.f_flags, &text(&root.f_fstypename)));
    }

    #[test]
    fn reads_a_record() {
        let record = record(COMMON, 0, calls::DIRECTORY, 0);
        let entry = entry(&record).unwrap().unwrap();
        assert_eq!(
            (entry.name, entry.kind, entry.device),
            (&b"name"[..], Kind::Directory, 7)
        );
        assert_eq!((entry.inode, entry.is_mount), (99, true));
        assert_eq!(entry.born, Some(1_000_000_002));
        assert_eq!(
            (entry.modified, entry.changed),
            (3_000_000_004, 5_000_000_006)
        );
    }

    #[test]
    fn knows_what_is_in_the_cloud() {
        let cloud = record(COMMON, 0, calls::DIRECTORY, calls::DATALESS);
        assert_eq!(entry(&cloud).unwrap().unwrap().kind, Kind::CloudDirectory);
        let file = record(COMMON, 0, 1, calls::DATALESS);
        assert_eq!(entry(&file).unwrap().unwrap().kind, Kind::File);
    }

    #[test]
    fn refuses_a_record_that_makes_no_sense() {
        let error = record(COMMON, 13, 1, 0);
        assert_eq!(entry(&error).unwrap().unwrap_err(), Errno::ACCESS);
        assert!(entry(&record(calls::ERROR, 0, 1, 0)).is_none());
        let whole = record(COMMON, 0, 1, 0);
        for length in 0..whole.len() - 5 {
            assert!(entry(&whole[..length]).is_none(), "{length}");
        }
    }
}
