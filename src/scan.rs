//! Reads a tree of directories on several threads.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use rustix::fs::fstat;
use rustix::io::Errno;

use crate::estimate::{Age, Clock, Doubt, Numbers, Recent};
use crate::progress::Progress;
use crate::system::{Disk, Entry, Kind, Lister, open_below, shared_bytes};
use crate::tree::{
    Birth, Directory, File, Index, LARGE, Link, Moment, ROOT, State, Sum, Tree, join,
};

/// Deeper directories are not read. No program can name them by their path.
const DEEPEST: u32 = 4096;
/// How many trees fit in an index.
const MOST: usize = Index::MAX as usize;

/// A directory whose content is not or not fully known, with its path below the
/// root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Problem {
    pub(crate) path: Vec<u8>,
    pub(crate) reason: Reason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    System(Errno),
    TooDeep,
    TooMany,
}

#[derive(Debug, Default)]
pub(crate) struct Scan {
    /// The number of the disk.
    pub(crate) device: u64,
    pub(crate) tree: Tree,
    /// What the times of the files say, for each directory of the tree.
    pub(crate) recent: Vec<Recent>,
    /// The same for each large file of the tree.
    pub(crate) ages: Vec<Age>,
    /// Files with a time that has yet to come.
    pub(crate) ahead: Sum,
    /// How much of the large new and changed files other files share.
    pub(crate) shared: u64,
    /// Whether every file that matters has a time of birth.
    pub(crate) has_births: bool,
    pub(crate) problems: Vec<Problem>,
    /// Places where another disk is mounted, below the root.
    pub(crate) others: Vec<Vec<u8>>,
}

/// One of the names of a file that has several.
struct Alias {
    directory: Index,
    /// Empty for a file that is not large.
    name: Box<[u8]>,
    device: u64,
    inode: u64,
    birth: Birth,
    bytes: u64,
    age: Age,
}

/// What one directory holds.
#[derive(Default)]
struct Found {
    directories: Vec<Directory>,
    recent: Vec<Recent>,
    files: Vec<(File, Age)>,
    names: Vec<Alias>,
    doubts: Vec<Doubt>,
    small: Sum,
    here: Recent,
    numbers: Numbers,
    lacks_births: bool,
    ahead: Sum,
    /// Files with something mounted on them, with their paths.
    mounts: Vec<Vec<u8>>,
    /// The inode, age and shared bytes of large files.
    sharing: Vec<(u64, Age, u64)>,
}

#[derive(Default)]
struct Shared {
    scan: Scan,
    names: Vec<Alias>,
    doubts: Vec<Doubt>,
    sharing: Vec<(u64, Age, u64)>,
    numbers: Numbers,
    waiting: Vec<(Index, u32)>,
    /// How many threads are reading a directory, which can add to the waiting.
    busy: usize,
}

struct Pool<'a> {
    root: &'a OwnedFd,
    device: u64,
    disk: &'a Disk,
    clock: Clock,
    progress: &'a Progress,
    shared: Mutex<Shared>,
    changed: Condvar,
}

/// Reads everything on the file system of `root` that is below it.
pub(crate) fn scan(
    root: &OwnedFd,
    disk: &Disk,
    since: Moment,
    now: Moment,
    threads: usize,
    progress: &Progress,
) -> std::io::Result<Scan> {
    let stat = fstat(root)?;
    let clock = Clock::new(since, disk.births(), now);
    let mut shared = Shared {
        waiting: vec![(ROOT, 0)],
        ..Shared::default()
    };
    let own = u64::try_from(stat.st_blocks)
        .unwrap_or(0)
        .saturating_mul(512);
    let born = disk.birth(root.as_fd());
    let mut recent = Recent::default();
    if born.is_some_and(|born| born > since) {
        recent.new.bytes = own;
    }
    shared.scan.device = device(&stat);
    shared.scan.has_births = true;
    shared.scan.recent.push(recent);
    shared.scan.tree.directories.push(Directory {
        parent: ROOT,
        name: Box::default(),
        inode: stat.st_ino,
        birth: born.into(),
        own,
        small: Sum::default(),
        state: State::Read,
    });
    let pool = Pool {
        root,
        device: device(&stat),
        disk,
        clock,
        progress,
        shared: Mutex::new(shared),
        changed: Condvar::new(),
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            // With fewer threads the work takes longer and is the same.
            let _ = std::thread::Builder::new().spawn_scoped(scope, || pool.work());
        }
        pool.work();
    });
    let shared = pool
        .shared
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    Ok(finish(shared, clock))
}

fn device(stat: &rustix::fs::Stat) -> u64 {
    #[cfg(target_os = "macos")]
    return stat.st_dev.cast_unsigned().into();
    #[cfg(target_os = "linux")]
    stat.st_dev
}

impl Pool<'_> {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn work(&self) {
        let mut lister = Lister::new();
        let mut found = Found::default();
        let mut shared = self.lock();
        loop {
            let Some((index, depth)) = shared.waiting.pop() else {
                if shared.busy == 0 {
                    self.changed.notify_all();
                    return;
                }
                shared = self
                    .changed
                    .wait(shared)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            shared.busy += 1;
            let path = shared.scan.tree.path(index);
            let inode = shared.scan.tree.directories[index as usize].inode;
            drop(shared);
            let result = self.read(&mut lister, &path, inode, index, &mut found);
            shared = self.lock();
            shared.busy -= 1;
            shared.take(index, depth, path, result, &mut found);
            if shared.busy == 0 || shared.waiting.len() > 1 {
                self.changed.notify_all();
            }
        }
    }

    fn read(
        &self,
        lister: &mut Lister,
        path: &[u8],
        inode: u64,
        index: Index,
        found: &mut Found,
    ) -> Result<(), Errno> {
        let directory = match open_below(self.root, path) {
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(()),
            directory => directory?,
        };
        let stat = fstat(&directory)?;
        if device(&stat) != self.device || stat.st_ino != inode {
            // Something else took its place since its name was read.
            return Ok(());
        }
        let result = lister.list(self.disk, directory.as_fd(), path, |entry| {
            if entry.kind != Kind::File {
                found.directory(entry, index, self.device, self.clock);
            } else if entry.is_mount {
                found.mounts.push(join(path, entry.name));
            } else {
                found.file(entry, index, self.clock);
                let age = self.clock.age(entry);
                if entry.can_share && entry.bytes >= LARGE && age != Age::Old {
                    let bytes = shared_bytes(directory.as_fd(), entry);
                    found.sharing.push((entry.inode, age, bytes));
                }
            }
        });
        let others = found.files.len() + found.names.len();
        self.progress.add(found.small.files + others as u64);
        result
    }
}

impl Found {
    fn directory(&mut self, entry: &Entry<'_>, parent: Index, device: u64, clock: Clock) {
        let is_other = entry.is_mount || entry.device != device;
        self.directories.push(Directory {
            parent,
            name: entry.name.into(),
            inode: entry.inode,
            birth: entry.born.into(),
            own: if is_other { 0 } else { entry.bytes },
            small: Sum::default(),
            state: if is_other {
                State::Mount
            } else if entry.kind == Kind::CloudDirectory {
                State::Cloud
            } else {
                State::Read
            },
        });
        let mut recent = Recent::default();
        if !is_other {
            self.numbers.see(entry, clock);
            if clock.age(entry) == Age::New {
                recent.new.bytes = entry.bytes;
            }
        }
        self.recent.push(recent);
    }

    fn file(&mut self, entry: &Entry<'_>, directory: Index, clock: Clock) {
        self.numbers.see(entry, clock);
        let age = clock.age(entry);
        if clock.is_ahead(entry) {
            self.ahead += Sum::file(entry.bytes);
        }
        self.lacks_births |= age != Age::Old && entry.born.is_none();
        let is_large = entry.bytes >= LARGE;
        if entry.names > 1 {
            let name = if is_large { entry.name } else { b"" };
            self.names.push(Alias {
                directory,
                name: name.into(),
                device: entry.device,
                inode: entry.inode,
                birth: entry.born.into(),
                bytes: entry.bytes,
                age,
            });
        } else if is_large {
            let file = File {
                directory,
                name: entry.name.into(),
                inode: entry.inode,
                birth: entry.born.into(),
                bytes: entry.bytes,
                has_more_names: false,
            };
            self.files.push((file, age));
        } else {
            self.small += Sum::file(entry.bytes);
            if let Age::Unsure { .. } = age {
                self.doubts.push(Doubt {
                    directory,
                    inode: entry.inode,
                    bytes: entry.bytes,
                    age,
                });
            } else {
                self.here.add(age, Sum::file(entry.bytes));
            }
        }
    }
}

impl Shared {
    /// Adds what a thread found, and leaves `found` empty.
    fn take(
        &mut self,
        index: Index,
        depth: u32,
        path: Vec<u8>,
        result: Result<(), Errno>,
        found: &mut Found,
    ) {
        let mut reason = result.err().map(Reason::System);
        let tree = &mut self.scan.tree;
        let first = tree.directories.len();
        let is_full = first + found.directories.len() > MOST;
        if is_full && !found.directories.is_empty() {
            reason = Some(Reason::TooMany);
            found.directories.clear();
            found.recent.clear();
        }
        let is_too_deep = depth >= DEEPEST && !found.directories.is_empty();
        for (place, directory) in (first..).zip(&mut found.directories) {
            if directory.state == State::Mount {
                self.scan.others.push(join(&path, &directory.name));
            } else if is_too_deep {
                directory.state = State::Unreadable;
            } else if directory.state == State::Read
                && let Ok(place) = Index::try_from(place)
            {
                self.waiting.push((place, depth + 1));
            }
        }
        if is_too_deep {
            reason = Some(Reason::TooDeep);
        }
        tree.directories.append(&mut found.directories);
        self.scan.recent.append(&mut found.recent);
        for (file, age) in found.files.drain(..) {
            tree.files.push(file);
            self.scan.ages.push(age);
        }
        self.names.append(&mut found.names);
        self.doubts.append(&mut found.doubts);
        self.numbers.merge(std::mem::take(&mut found.numbers));
        self.sharing.append(&mut found.sharing);
        self.scan.has_births &= !std::mem::take(&mut found.lacks_births);
        let here = &mut tree.directories[index as usize];
        here.small = std::mem::take(&mut found.small);
        if reason.is_some() {
            here.state = State::Unreadable;
        }
        let recent = std::mem::take(&mut found.here);
        self.scan.ahead += std::mem::take(&mut found.ahead);
        self.scan.others.append(&mut found.mounts);
        self.scan.recent[index as usize].merge(recent);
        if let Some(reason) = reason {
            self.scan.problems.push(Problem { path, reason });
        }
    }
}

/// Decides what only the whole tree can tell: which name of a file counts, and
/// the age of files whose times prove nothing.
fn finish(shared: Shared, clock: Clock) -> Scan {
    let Shared {
        mut scan,
        names,
        doubts,
        numbers,
        mut sharing,
        ..
    } = shared;
    for name in one_each(names, &scan.tree) {
        if name.bytes >= LARGE {
            scan.tree.files.push(File {
                directory: name.directory,
                name: name.name,
                inode: name.inode,
                birth: name.birth,
                bytes: name.bytes,
                has_more_names: true,
            });
            scan.ages.push(name.age);
        } else {
            let age = numbers.decide(name.age, name.inode);
            let sum = Sum::file(name.bytes);
            scan.recent[name.directory as usize].add(age, sum);
            scan.tree.links.push(Link {
                directory: name.directory,
                inode: name.inode,
                bytes: name.bytes,
            });
        }
    }
    for doubt in doubts {
        let age = numbers.decide(doubt.age, doubt.inode);
        let sum = Sum::file(doubt.bytes);
        scan.recent[doubt.directory as usize].add(age, sum);
    }
    for (file, age) in scan.tree.files.iter().zip(&mut scan.ages) {
        *age = numbers.decide(*age, file.inode);
    }
    // A file with several names is in the list once for each.
    sharing.sort_by_key(|&(inode, ..)| inode);
    sharing.dedup_by_key(|&mut (inode, ..)| inode);
    sharing
        .retain(|&(inode, age, _)| matches!(numbers.decide(age, inode), Age::New | Age::Changed));
    scan.shared = sharing.iter().map(|&(.., bytes)| bytes).sum();
    scan.has_births |= clock.is_ordered();
    scan.problems
        .sort_by(|one, other| one.path.cmp(&other.path));
    scan.others.sort();
    scan
}

/// Keeps one name of each file: the one in the directory with the lowest inode,
/// which is mostly the oldest. A copy of a tree that is made of hard links then
/// leaves its files where they were.
fn one_each(names: Vec<Alias>, tree: &Tree) -> Vec<Alias> {
    let rank = |name: &Alias| tree.directories[name.directory as usize].inode;
    let mut kept: HashMap<(u64, u64), Alias> = HashMap::with_capacity(names.len() / 2);
    for name in names {
        match kept.entry((name.device, name.inode)) {
            std::collections::hash_map::Entry::Vacant(place) => {
                place.insert(name);
            }
            std::collections::hash_map::Entry::Occupied(mut place) => {
                if (rank(&name), &name.name) < (rank(place.get()), &place.get().name) {
                    place.insert(name);
                }
            }
        }
    }
    kept.into_values().collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, symlink};

    use super::*;
    use crate::place::Place;

    fn pool<'a>(place: &'a Place, progress: &'a Progress) -> Pool<'a> {
        Pool {
            root: &place.directory,
            device: device(&fstat(&place.directory).unwrap()),
            disk: &place.disk,
            clock: Clock::new(0, place.disk.births(), 0),
            progress,
            shared: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    #[test]
    fn leaves_a_directory_that_was_swapped_alone() {
        let tree = tempfile::tempdir().unwrap();
        fs::create_dir(tree.path().join("a")).unwrap();
        fs::write(tree.path().join("a/file"), "x").unwrap();
        symlink("a", tree.path().join("link")).unwrap();
        let place = Place::find(tree.path()).unwrap();
        let progress = Progress::start(false);
        let pool = pool(&place, &progress);
        let inode = fs::metadata(tree.path().join("a")).unwrap().ino();
        let files = |path: &[u8], inode| {
            let mut found = Found::default();
            let result = pool.read(&mut Lister::new(), path, inode, 0, &mut found);
            assert_eq!(result, Ok(()));
            found.small.files
        };
        assert_eq!(files(b"a", inode), 1);
        assert_eq!(files(b"a", inode + 1), 0);
        assert_eq!(files(b"link", inode), 0);
        assert_eq!(files(b"gone", inode), 0);
    }

    #[test]
    fn enters_no_mount_and_nothing_in_the_cloud() {
        let entry = |kind, is_mount, device| Entry {
            name: b"name",
            kind,
            is_mount,
            device,
            inode: 5,
            names: 2,
            bytes: 4096,
            can_share: false,
            born: Some(10),
            modified: 10,
            changed: 10,
        };
        let clock = Clock::new(0, crate::system::Births::Claimed, 100);
        let mut shared = Shared::default();
        let mut found = Found::default();
        for (kind, is_mount, device) in [
            (Kind::Directory, false, 1),
            (Kind::Directory, true, 1),
            (Kind::Directory, false, 2),
            (Kind::CloudDirectory, false, 1),
        ] {
            found.directory(&entry(kind, is_mount, device), ROOT, 1, clock);
        }
        shared
            .scan
            .tree
            .directories
            .push(found.directories[0].clone());
        shared.scan.recent.push(Recent::default());
        shared.take(ROOT, 0, Vec::new(), Ok(()), &mut found);
        assert_eq!(shared.waiting, [(1, 1)]);
        assert_eq!(shared.scan.others, [b"name", b"name"]);
    }

    #[test]
    fn stops_where_directories_are_too_deep() {
        let clock = Clock::new(0, crate::system::Births::Claimed, 100);
        let mut found = Found::default();
        let entry = Entry {
            name: b"name",
            kind: Kind::Directory,
            is_mount: false,
            device: 1,
            inode: 5,
            names: 2,
            bytes: 0,
            can_share: false,
            born: None,
            modified: 10,
            changed: 10,
        };
        found.directory(&entry, ROOT, 1, clock);
        let mut shared = Shared::default();
        shared
            .scan
            .tree
            .directories
            .push(found.directories[0].clone());
        shared.scan.recent.push(Recent::default());
        shared.take(ROOT, DEEPEST, b"deep".to_vec(), Ok(()), &mut found);
        assert_eq!(shared.waiting, []);
        let problem = Problem {
            path: b"deep".to_vec(),
            reason: Reason::TooDeep,
        };
        assert_eq!(shared.scan.problems, [problem]);
    }
}
