//! Calls of macOS that no library wraps. Each one fills a buffer of bytes, and
//! what is in it is read outside this file.

use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::ptr::{from_mut, null_mut};

use rustix::io::{Errno, Result};

const RETURNED_ATTRIBUTES: u32 = 0x8000_0000;
pub(super) const ERROR: u32 = 0x2000_0000;
/// What every file system tells about every entry.
pub(super) const ALWAYS: u32 = libc::ATTR_CMN_NAME
    | libc::ATTR_CMN_DEVID
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_CRTIME
    | libc::ATTR_CMN_MODTIME
    | libc::ATTR_CMN_CHGTIME
    | libc::ATTR_CMN_FLAGS
    | libc::ATTR_CMN_FILEID;
pub(super) const MOUNT_STATUS: u32 = libc::ATTR_DIR_MOUNTSTATUS;
pub(super) const DIRECTORY_SIZE: u32 = libc::ATTR_DIR_ALLOCSIZE;
pub(super) const NAMES: u32 = libc::ATTR_FILE_LINKCOUNT;
pub(super) const FILE_SIZE: u32 = libc::ATTR_FILE_ALLOCSIZE;
pub(super) const EXTENDED_FLAGS: u32 = libc::ATTR_CMNEXT_EXT_FLAGS;

/// Values of the attributes.
pub(super) const DIRECTORY: u32 = 2;
pub(super) const IS_MOUNT_POINT: u32 = 1;
pub(super) const DATALESS: u32 = 0x4000_0000;
pub(super) const MAY_SHARE_BLOCKS: u64 = 1;

fn wanted(common: u32, volume: u32, directory: u32, file: u32) -> libc::attrlist {
    libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: common,
        volattr: volume,
        dirattr: directory,
        fileattr: file,
        forkattr: 0,
    }
}

/// Fills `buffer` with the next entries of a directory and returns how many
/// there are. Zero is the end.
pub(super) fn entries(directory: BorrowedFd<'_>, buffer: &mut [u8]) -> Result<usize> {
    let mut wanted = wanted(
        RETURNED_ATTRIBUTES | ERROR | ALWAYS,
        0,
        MOUNT_STATUS | DIRECTORY_SIZE,
        NAMES | FILE_SIZE,
    );
    wanted.forkattr = EXTENDED_FLAGS;
    // SAFETY: the descriptor is open for as long as it is borrowed, the list is
    // the structure that the call reads, and it writes at most the given length
    // into the buffer.
    let count = unsafe {
        libc::getattrlistbulk(
            directory.as_raw_fd(),
            from_mut(&mut wanted).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            libc::FSOPT_ATTR_CMN_EXTENDED.into(),
        )
    };
    usize::try_from(count).map_err(|_| last_error())
}

/// What the volume that is mounted on `mount` uses, in bytes.
pub(super) fn used_by_volume(mount: &CStr) -> Option<u64> {
    let mut wanted = wanted(0, libc::ATTR_VOL_INFO | libc::ATTR_VOL_SPACEUSED, 0, 0);
    let mut buffer = [0; 12];
    // SAFETY: the path ends with a zero, the list is the structure that the call
    // reads, and it writes at most the given length into the buffer.
    let code = unsafe {
        libc::getattrlist(
            mount.as_ptr(),
            from_mut(&mut wanted).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
        )
    };
    number(code, buffer)
}

/// The identifier of the volume that is mounted on `mount`.
pub(super) fn id_of_volume(mount: &CStr) -> Option<Vec<u8>> {
    let mut wanted = wanted(0, libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID, 0, 0);
    let mut buffer = [0; 20];
    // SAFETY: the path ends with a zero, the list is the structure that the call
    // reads, and it writes at most the given length into the buffer.
    let code = unsafe {
        libc::getattrlist(
            mount.as_ptr(),
            from_mut(&mut wanted).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
        )
    };
    let (length, id) = buffer.split_at(4);
    let is_known = code == 0 && length == 20_u32.to_ne_bytes() && id != [0; 16];
    is_known.then(|| id.to_vec())
}

/// How much of a file is not shared with any other.
pub(super) fn private_bytes(directory: BorrowedFd<'_>, name: &CStr) -> Option<u64> {
    let mut wanted = wanted(0, 0, 0, 0);
    wanted.forkattr = libc::ATTR_CMNEXT_PRIVATESIZE;
    let mut buffer = [0; 12];
    let options = libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED;
    // SAFETY: the descriptor is open for as long as it is borrowed, the name ends
    // with a zero, the list is the structure that the call reads, and it writes
    // at most the given length into the buffer.
    let code = unsafe {
        libc::getattrlistat(
            directory.as_raw_fd(),
            name.as_ptr(),
            from_mut(&mut wanted).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            options.into(),
        )
    };
    number(code, buffer)
}

/// The answer to a question for one number, after the length of the answer.
fn number(code: libc::c_int, buffer: [u8; 12]) -> Option<u64> {
    let (length, number) = buffer.split_at(4);
    let is_whole = code == 0 && length == 12_u32.to_ne_bytes();
    let number = number.first_chunk().copied().map(u64::from_ne_bytes);
    number.filter(|_| is_whole)
}

/// Every mounted file system, as the system remembers it. None of them is asked.
pub(super) fn mounts() -> Vec<libc::statfs> {
    // SAFETY: without a buffer the call only counts.
    let count = unsafe { libc::getfsstat(null_mut(), 0, libc::MNT_NOWAIT) };
    // More can be mounted between the two calls.
    let room = usize::try_from(count).unwrap_or(0) + 16;
    let mut mounts: Vec<libc::statfs> = Vec::with_capacity(room);
    let size = libc::c_int::try_from(room * size_of::<libc::statfs>()).unwrap_or(0);
    // SAFETY: the call writes at most the given length into the buffer, which
    // has room for that much, and returns how many it wrote.
    unsafe {
        let count = libc::getfsstat(mounts.as_mut_ptr(), size, libc::MNT_NOWAIT);
        mounts.set_len(usize::try_from(count).unwrap_or(0).min(room));
    }
    mounts
}

/// The numbers of all processes.
pub(super) fn processes() -> Vec<libc::c_int> {
    // More can start between the two calls.
    const MARGIN: usize = 1000;
    // SAFETY: without a buffer the call only counts.
    let count = unsafe { libc::proc_listallpids(null_mut(), 0) };
    let mut processes = vec![0; usize::try_from(count).unwrap_or(0) + MARGIN];
    // SAFETY: the call writes at most the given length into the buffer, and
    // every value is a number.
    let count =
        unsafe { libc::proc_listallpids(processes.as_mut_ptr().cast(), length(&processes)) };
    processes.truncate(usize::try_from(count).unwrap_or(0));
    processes
}

/// The descriptors of the files that a process has open. An error is the answer
/// for a process of another user.
pub(super) fn open_files(process: libc::c_int) -> Result<Vec<libc::c_int>> {
    const NONE: libc::proc_fdinfo = libc::proc_fdinfo {
        proc_fd: 0,
        proc_fdtype: 0,
    };
    let mut found = vec![NONE; 256];
    loop {
        // SAFETY: the call writes at most the given length into the buffer, and
        // every value is a number.
        let written = unsafe {
            libc::proc_pidinfo(
                process,
                libc::PROC_PIDLISTFDS,
                0,
                found.as_mut_ptr().cast(),
                length(&found),
            )
        };
        if written <= 0 {
            return Err(last_error());
        }
        let count = usize::try_from(written).unwrap_or(0) / size_of::<libc::proc_fdinfo>();
        if count < found.len() {
            found.truncate(count);
            break;
        }
        found.resize(found.len() * 2, NONE);
    }
    let files = found
        .iter()
        .filter(|file| i64::from(file.proc_fdtype) == i64::from(libc::PROX_FDTYPE_VNODE));
    Ok(files.map(|file| file.proc_fd).collect())
}

/// What `proc_pidfdinfo` writes about a file: 24 bytes about how it is open, and
/// the file.
#[repr(C)]
struct OpenFile {
    how: [u64; 3],
    file: libc::vnode_info,
}

pub(super) fn open_file(process: libc::c_int, descriptor: libc::c_int) -> Option<libc::vinfo_stat> {
    const PROC_PIDFDVNODEINFO: libc::c_int = 1;
    let mut found = MaybeUninit::<OpenFile>::zeroed();
    let size = libc::c_int::try_from(size_of::<OpenFile>()).ok()?;
    // SAFETY: the call writes at most the given length into the buffer.
    let written = unsafe {
        libc::proc_pidfdinfo(
            process,
            descriptor,
            PROC_PIDFDVNODEINFO,
            found.as_mut_ptr().cast(),
            size,
        )
    };
    // SAFETY: every field is a number, for which zeros and all other bytes are
    // valid.
    let found = unsafe { found.assume_init() };
    (written == size).then_some(found.file.vi_stat)
}

pub(super) fn program(process: libc::c_int) -> Vec<u8> {
    let mut name = [0_u8; 256];
    // SAFETY: the call writes at most the given length into the buffer.
    let written = unsafe { libc::proc_name(process, name.as_mut_ptr().cast(), 256) };
    name[..usize::try_from(written).unwrap_or(0)].to_vec()
}

fn length<T>(buffer: &[T]) -> libc::c_int {
    libc::c_int::try_from(size_of_val(buffer)).unwrap_or(libc::c_int::MAX)
}

fn last_error() -> Errno {
    let error = std::io::Error::last_os_error();
    Errno::from_io_error(&error).unwrap_or(Errno::IO)
}
