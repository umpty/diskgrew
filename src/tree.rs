//! What a scan keeps of a disk: every directory, and the files that matter on
//! their own.

use std::iter::Sum as IteratorSum;
use std::ops::{Add, AddAssign};

/// Files from this size are kept one by one. Smaller ones are added up in their
/// directory.
pub(crate) const LARGE: u64 = 1_000_000;

/// The place of a directory in the tree. A parent always comes before what is
/// in it.
pub(crate) type Index = u32;

pub(crate) const ROOT: Index = 0;

/// Nanoseconds since 1970.
pub(crate) type Moment = i64;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Sum {
    pub(crate) bytes: u64,
    pub(crate) files: u64,
}

impl Sum {
    pub(crate) fn file(bytes: u64) -> Self {
        Self { bytes, files: 1 }
    }
}

impl Add for Sum {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            bytes: self.bytes.saturating_add(other.bytes),
            files: self.files.saturating_add(other.files),
        }
    }
}

impl AddAssign for Sum {
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl IteratorSum for Sum {
    fn sum<I: Iterator<Item = Self>>(all: I) -> Self {
        all.fold(Self::default(), Add::add)
    }
}

/// Tells apart two files that got the same inode one after the other. It is made
/// from the time of birth, and zero when that is not known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) struct Birth(pub(crate) u32);

impl From<Option<Moment>> for Birth {
    fn from(born: Option<Moment>) -> Self {
        let Some(born) = born else {
            return Self(0);
        };
        // The multiplier of Knuth spreads every bit of the time over the result.
        let spread = born.cast_unsigned().wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let [.., a, b, c, d] = (spread >> 32).to_be_bytes();
        Self(u32::from_be_bytes([a, b, c, d]).max(1))
    }
}

/// Whether the content of a directory is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    Read,
    /// All of it or a part could not be read.
    Unreadable,
    /// Another disk is mounted here, or this one a second time.
    Mount,
    /// Its content is in the cloud, and takes nothing here.
    Cloud,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Directory {
    /// The root is its own parent.
    pub(crate) parent: Index,
    pub(crate) name: Box<[u8]>,
    pub(crate) inode: u64,
    pub(crate) birth: Birth,
    /// What the directory itself takes.
    pub(crate) own: u64,
    /// Files that are not large and have one name.
    pub(crate) small: Sum,
    pub(crate) state: State,
}

/// A large file. With several names it is kept under one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct File {
    pub(crate) directory: Index,
    pub(crate) name: Box<[u8]>,
    pub(crate) inode: u64,
    pub(crate) birth: Birth,
    pub(crate) bytes: u64,
    /// Whether it has names that are not kept here.
    pub(crate) has_more_names: bool,
}

/// A file with several names that is not large.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Link {
    pub(crate) directory: Index,
    pub(crate) inode: u64,
    pub(crate) bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Tree {
    pub(crate) directories: Vec<Directory>,
    pub(crate) files: Vec<File>,
    pub(crate) links: Vec<Link>,
}

impl Tree {
    /// The path below the root, without a leading slash. The root is empty.
    pub(crate) fn path(&self, index: Index) -> Vec<u8> {
        path(index, |index| {
            let directory = &self.directories[index as usize];
            (directory.parent, &directory.name)
        })
    }

    /// The part of the tree at a path below the root, as a tree of its own.
    pub(crate) fn below(&self, path: &[u8]) -> Option<Self> {
        let mut root = ROOT;
        for name in path.split(|&byte| byte == b'/') {
            let mut directories = (ROOT..).zip(&self.directories).skip(1);
            root = directories.find_map(|(index, directory)| {
                let is_it = directory.parent == root && *directory.name == *name;
                // What is mounted there is another disk, with another history.
                (is_it && directory.state != State::Mount).then_some(index)
            })?;
        }
        let mut part = Self::default();
        let mut places: Vec<Option<Index>> = vec![None; self.directories.len()];
        for (index, directory) in (ROOT..).zip(&self.directories) {
            let is_root = index == root;
            let parent = places[directory.parent as usize].filter(|_| index != ROOT);
            let Some(parent) = parent.or(is_root.then_some(ROOT)) else {
                continue;
            };
            places[index as usize] = Index::try_from(part.directories.len()).ok();
            part.directories.push(Directory {
                parent,
                name: if is_root {
                    Box::default()
                } else {
                    directory.name.clone()
                },
                ..directory.clone()
            });
        }
        let place = |directory: Index| places[directory as usize];
        part.files = self
            .files
            .iter()
            .filter_map(|file| {
                let directory = place(file.directory)?;
                Some(File {
                    directory,
                    ..file.clone()
                })
            })
            .collect();
        part.links = self
            .links
            .iter()
            .filter_map(|link| {
                let directory = place(link.directory)?;
                Some(Link {
                    directory,
                    ..link.clone()
                })
            })
            .collect();
        Some(part)
    }

    /// Whether anything is in a directory.
    pub(crate) fn has_content(&self, index: Index) -> bool {
        let is_here = |directory: Index| directory == index;
        self.directories[index as usize].small.files > 0
            || self
                .directories
                .iter()
                .skip(1)
                .any(|directory| is_here(directory.parent))
            || self.files.iter().any(|file| is_here(file.directory))
            || self.links.iter().any(|link| is_here(link.directory))
    }

    /// What everything takes, in bytes.
    pub(crate) fn total(&self) -> u64 {
        let directories = self
            .directories
            .iter()
            .map(|directory| directory.own.saturating_add(directory.small.bytes));
        let files = self.files.iter().map(|file| file.bytes);
        let links = self.links.iter().map(|link| link.bytes);
        directories
            .chain(files)
            .chain(links)
            .fold(0, u64::saturating_add)
    }
}

/// Joins the names from the root down to `index`.
pub(crate) fn path<'a>(index: Index, step: impl Fn(Index) -> (Index, &'a [u8])) -> Vec<u8> {
    let mut names = Vec::new();
    let mut at = index;
    while at != ROOT {
        let (parent, name) = step(at);
        names.push(name);
        at = parent;
    }
    names.reverse();
    names.join(&b'/')
}

/// Joins a path below the root and a name in it.
pub(crate) fn join(directory: &[u8], name: &[u8]) -> Vec<u8> {
    if directory.is_empty() {
        return name.to_vec();
    }
    [directory, name].join(&b'/')
}
