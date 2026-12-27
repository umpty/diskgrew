//! The path that is examined, and how paths below it are written.

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, statat};

use crate::system::{self, Disk};
use crate::tree::{Birth, join};

/// On macOS the system and the files of its users are two volumes that look like
/// one. `/` is the first of them, which cannot grow.
#[cfg(target_os = "macos")]
const USERS: (&str, &str) = ("/System/Volumes/Data", "/usr/share/firmlinks");

/// Pairs of a path below the volume and the shorter one that people use.
type Names = Vec<(Vec<u8>, Vec<u8>)>;

pub(crate) struct Place {
    /// The path as the user knows it, absolute and without links.
    path: PathBuf,
    /// The path that is read.
    read: PathBuf,
    names: Names,
    pub(crate) directory: OwnedFd,
    pub(crate) disk: Disk,
}

impl Place {
    pub(crate) fn find(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let (read, names) = volume(&path).unwrap_or_else(|| (path.clone(), Vec::new()));
        let directory = system::open(&read)?;
        let disk = Disk::new(&read, directory.as_fd());
        Ok(Self {
            path,
            read,
            names,
            directory,
            disk,
        })
    }

    /// A directory that is called something else, for tests of what is written.
    #[cfg(test)]
    pub(crate) fn called(name: &str) -> Self {
        let mut place = Self::find(&std::env::temp_dir()).unwrap();
        place.path = name.into();
        place.read = name.into();
        place
    }

    pub(crate) fn path(&self) -> &[u8] {
        self.path.as_os_str().as_bytes()
    }

    /// Whether the examined directory is certainly the one with this inode and
    /// birth, on the disk with this identifier.
    pub(crate) fn is_same(&self, disk: &[u8], inode: u64, birth: Birth) -> bool {
        let own = Birth::from(self.disk.birth(self.directory.as_fd()));
        let is_same = |stat: rustix::fs::Stat| stat.st_ino == inode;
        rustix::fs::fstat(&self.directory).is_ok_and(is_same)
            && own == birth
            && match self.disk.id() {
                Some(id) if !disk.is_empty() => id == disk,
                // The root of a disk has the same inode on each one.
                _ => own != Birth::default(),
            }
    }

    /// Whether a later run can recognise this directory.
    pub(crate) fn can_be_recognised(&self) -> bool {
        self.disk.id().is_some() || self.disk.birth(self.directory.as_fd()).is_some()
    }

    /// Whether there is a file at a path below it now.
    pub(crate) fn has_file(&self, below: &[u8]) -> bool {
        let (directory, name) = match below.iter().rposition(|&byte| byte == b'/') {
            Some(end) => (&below[..end], &below[end + 1..]),
            None => (&b""[..], below),
        };
        let directory = system::open_below(&self.directory, directory);
        let flags = AtFlags::SYMLINK_NOFOLLOW;
        directory.is_ok_and(|directory| statat(directory, name, flags).is_ok())
    }

    /// The full path of what is at `below`, with the name that people use.
    pub(crate) fn full(&self, below: &[u8]) -> Vec<u8> {
        if below.is_empty() {
            return self.path().to_vec();
        }
        for (long, short) in &self.names {
            match below.strip_prefix(&long[..]) {
                Some([]) => return short.clone(),
                Some([b'/', rest @ ..]) => return join(short, rest),
                _ => {}
            }
        }
        let read = self.read.as_os_str().as_bytes();
        [read.strip_suffix(b"/").unwrap_or(read), below].join(&b'/')
    }
}

#[cfg(target_os = "macos")]
fn volume(path: &Path) -> Option<(PathBuf, Names)> {
    let (users, table) = USERS;
    if path != Path::new("/") || !Path::new(users).is_dir() {
        return None;
    }
    Some((users.into(), short_names(&std::fs::read(table).ok()?)))
}

#[cfg(target_os = "linux")]
fn volume(_path: &Path) -> Option<(PathBuf, Names)> {
    None
}

/// Reads lines that hold the short path, a tab, and the path on the volume.
#[cfg(target_os = "macos")]
fn short_names(table: &[u8]) -> Names {
    let line = |line: &[u8]| {
        let middle = line.iter().position(|&byte| byte == b'\t')?;
        let (short, long) = (&line[..middle], &line[middle + 1..]);
        (!short.is_empty() && !long.is_empty()).then(|| (long.to_vec(), short.to_vec()))
    };
    table
        .split(|&byte| byte == b'\n')
        .filter_map(line)
        .collect()
}

#[cfg(test)]
mod identity {
    use super::*;

    #[test]
    fn a_directory_is_only_the_same_when_that_is_certain() {
        let tree = tempfile::tempdir().unwrap();
        let mut place = Place::find(tree.path()).unwrap();
        let inode = rustix::fs::fstat(&place.directory).unwrap().st_ino;
        let birth = Birth::from(place.disk.birth(place.directory.as_fd()));
        assert_ne!(birth, Birth::default());
        for (id, disk, birth, is_same) in [
            (Some("one"), "one", birth, true),
            (Some("one"), "two", birth, false),
            (Some("one"), "", birth, true),
            (None, "one", birth, true),
            (None, "", birth, true),
            (None, "", Birth::default(), false),
            (Some("one"), "one", Birth::default(), false),
        ] {
            place.disk.set_id(id);
            let found = place.is_same(disk.as_bytes(), inode, birth);
            assert_eq!(found, is_same, "{id:?} {disk} {birth:?}");
        }
        assert!(!place.is_same(b"", inode + 1, birth));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn uses_the_short_names_of_macos() {
        let mut place = Place::find(&std::env::temp_dir()).unwrap();
        place.path = "/".into();
        place.read = USERS.0.into();
        place.names = short_names(b"/Users\tUsers\n/usr/local\tusr/local\nbroken\n\t\n");
        let full = |below: &[u8]| String::from_utf8(place.full(below)).unwrap();
        assert_eq!(full(b""), "/");
        assert_eq!(full(b"Users"), "/Users");
        assert_eq!(full(b"Users/anna/a"), "/Users/anna/a");
        assert_eq!(full(b"usr/local/bin"), "/usr/local/bin");
        assert_eq!(full(b"UsersOld/a"), "/System/Volumes/Data/UsersOld/a");
        assert_eq!(full(b".Trashes"), "/System/Volumes/Data/.Trashes");
    }

    #[test]
    fn the_disk_of_macos_is_that_of_its_users() {
        let (read, names) = volume(Path::new("/")).unwrap();
        assert_eq!(read, Path::new(USERS.0));
        assert!(names.contains(&(b"Users".to_vec(), b"/Users".to_vec())));
        assert_eq!(volume(Path::new("/Users")), None);
    }
}
