//! Calls of macOS that no library wraps. Each one fills a buffer of bytes, and
//! what is in it is read outside this file.

use std::ffi::CStr;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::ptr::from_mut;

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

/// Values of the attributes.
pub(super) const DIRECTORY: u32 = 2;
pub(super) const IS_MOUNT_POINT: u32 = 1;
pub(super) const DATALESS: u32 = 0x4000_0000;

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
    // SAFETY: the descriptor is open for as long as it is borrowed, the list is
    // the structure that the call reads, and it writes at most the given length
    // into the buffer.
    let count = unsafe {
        libc::getattrlistbulk(
            directory.as_raw_fd(),
            from_mut(&mut wanted).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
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
    let (length, used) = buffer.split_at(4);
    let is_whole = length == 12_u32.to_ne_bytes();
    (code == 0 && is_whole)
        .then(|| used.try_into().map(u64::from_ne_bytes).ok())
        .flatten()
}

fn last_error() -> Errno {
    let error = std::io::Error::last_os_error();
    Errno::from_io_error(&error).unwrap_or(Errno::IO)
}
