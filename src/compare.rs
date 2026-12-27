//! Compares two states of one disk.
//!
//! Files and directories are the same when their inode and birth are, whatever
//! they are called now. Those that are left are compared by their path, so a
//! file that was written anew under its old name grew by the difference.

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::rows::{Place, Rows, What};
use crate::tree::{Birth, Directory, File, Index, State, Sum, Tree, join};

/// A directory of now, or one that is gone.
#[derive(Debug, Clone)]
pub(crate) struct Node<'a> {
    parent: Index,
    name: &'a [u8],
    was_there: bool,
    is_there: bool,
    /// What the directory itself and its small files took and take.
    own: Change,
    /// The same with everything below it.
    whole: Change,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) then: u64,
    pub(crate) now: u64,
}

/// A large file. Then or now is empty when it was not there or not large.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Item<'a> {
    directory: Index,
    name: &'a [u8],
    then: Option<u64>,
    now: Option<u64>,
    /// Its place among the large files of now.
    index: Option<usize>,
}

/// Something that has another path now and is otherwise the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Moved {
    pub(crate) from: Vec<u8>,
    pub(crate) to: Vec<u8>,
    pub(crate) bytes: u64,
}

#[derive(Debug)]
pub(crate) struct Comparison<'a> {
    nodes: Vec<Node<'a>>,
    items: Vec<Item<'a>>,
    /// The largest first.
    pub(crate) moved: Vec<Moved>,
    /// Directories that could be read only then or only now. What is in them
    /// counts for nothing.
    pub(crate) unknown: Vec<Vec<u8>>,
    /// Directories that something was mounted on in one of the two states. What
    /// is in them counts for nothing either.
    pub(crate) mounted: Vec<Vec<u8>>,
    /// Whether one of those had something in it in the other.
    pub(crate) hides: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Grew,
    Shrank,
}

/// What is known about the place of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum History {
    /// With what it takes now.
    New(u64),
    /// With what it took.
    Gone(u64),
    Changed(Change),
    /// A file that was there and not large enough to be recorded, with what it
    /// takes now.
    WasSmall(u64),
    /// A file that is there and no longer large, with what it took.
    IsSmall(u64),
}

impl Change {
    fn of(self, direction: Direction) -> u64 {
        match direction {
            Direction::Grew => self.now.saturating_sub(self.then),
            Direction::Shrank => self.then.saturating_sub(self.now),
        }
    }
}

impl std::ops::AddAssign for Change {
    fn add_assign(&mut self, other: Self) {
        self.then = self.then.saturating_add(other.then);
        self.now = self.now.saturating_add(other.now);
    }
}

impl Item<'_> {
    fn change(&self) -> Change {
        Change {
            then: self.then.unwrap_or(0),
            now: self.now.unwrap_or(0),
        }
    }
}

impl Comparison<'_> {
    /// Lets `choose` find the rows for what changed in one direction.
    pub(crate) fn rows(
        &self,
        direction: Direction,
        choose: impl FnOnce(&[Place<'_>], &[Place<'_>]) -> Rows,
    ) -> Rows {
        let place = |parent, name, change: Change| Place {
            parent,
            name,
            sum: Sum {
                bytes: change.of(direction),
                files: 0,
            },
        };
        let nodes = self
            .nodes
            .iter()
            .map(|node| place(node.parent, node.name, node.own));
        let items = self
            .items
            .iter()
            .map(|item| place(item.directory, item.name, item.change()));
        choose(&nodes.collect::<Vec<_>>(), &items.collect::<Vec<_>>())
    }

    /// `is_new` tells whether a large file of now was made since then.
    pub(crate) fn past(&self, what: What, is_new: impl Fn(usize) -> bool) -> History {
        match what {
            What::Directory(index) => {
                let node = &self.nodes[index as usize];
                match (node.was_there, node.is_there) {
                    (false, _) => History::New(node.whole.now),
                    (_, false) => History::Gone(node.whole.then),
                    _ => History::Changed(node.whole),
                }
            }
            What::File(index) => {
                let item = &self.items[index];
                let change = item.change();
                match (item.then, item.index) {
                    (Some(_), Some(_)) => History::Changed(change),
                    (Some(then), None) => History::Gone(then),
                    (None, Some(index)) if !is_new(index) => History::WasSmall(change.now),
                    (None, _) => History::New(change.now),
                }
            }
        }
    }
}

pub(crate) fn compare<'a>(then: &'a Tree, now: &'a Tree) -> Comparison<'a> {
    let pairs = Pairs::find(&then.directories, &now.directories);
    let closed = Closed::find(&then.directories, &now.directories, &pairs);
    let content = |directory: &Directory| directory.own.saturating_add(directory.small.bytes);
    let mut nodes: Vec<Node<'a>> = Vec::with_capacity(now.directories.len());
    for (index, directory) in now.directories.iter().enumerate() {
        let old = pairs.then[index].map(|old| &then.directories[old as usize]);
        let mut node = Node::new(directory.parent, &directory.name);
        node.is_there = true;
        node.was_there = old.is_some();
        if !closed.now[index] {
            node.own.now = content(directory);
            node.own.then = old.map_or(0, content);
        }
        nodes.push(node);
    }
    // Where each directory of then is among the nodes.
    let mut places: Vec<Index> = Vec::with_capacity(then.directories.len());
    for (index, directory) in then.directories.iter().enumerate() {
        let place = pairs.now[index].unwrap_or_else(|| {
            let mut node = Node::new(places[directory.parent as usize], &directory.name);
            node.was_there = true;
            if !closed.then[index] {
                node.own.then = content(directory);
            }
            nodes.push(node);
            Index::try_from(nodes.len() - 1).unwrap_or(Index::MAX)
        });
        places.push(place);
    }
    add_links(then, now, &places, &closed, &mut nodes);
    let (items, mut moved) = files(then, now, &pairs, &places, &closed);
    for node in &mut nodes {
        node.whole = node.own;
    }
    for item in &items {
        nodes[item.directory as usize].whole += item.change();
    }
    for index in (1..nodes.len()).rev() {
        let Node { parent, whole, .. } = nodes[index];
        nodes[parent as usize].whole += whole;
    }
    moved.extend(moved_directories(then, now, &pairs, &closed, &nodes));
    moved.sort_by(|one, other| {
        (Reverse(one.bytes), &one.to).cmp(&(Reverse(other.bytes), &other.to))
    });
    let mut unknown = Vec::new();
    let mut mounted = Vec::new();
    let mut hides = false;
    for (index, old) in (0..).zip(&pairs.then) {
        let Some(old) = *old else {
            continue;
        };
        let was = &then.directories[old as usize];
        let is = &now.directories[index as usize];
        if is_known(was) == is_known(is) {
            continue;
        }
        if was.state != State::Mount && is.state != State::Mount {
            unknown.push(now.path(index));
            continue;
        }
        mounted.push(now.path(index));
        hides |= if is_known(was) {
            then.has_content(old)
        } else {
            now.has_content(index)
        };
    }
    unknown.sort();
    mounted.sort();
    Comparison {
        nodes,
        items,
        moved,
        unknown,
        mounted,
        hides,
    }
}

impl<'a> Node<'a> {
    fn new(parent: Index, name: &'a [u8]) -> Self {
        Self {
            parent,
            name,
            was_there: false,
            is_there: false,
            own: Change::default(),
            whole: Change::default(),
        }
    }
}

/// The directories of then and now that are the same, seen from both sides.
struct Pairs {
    then: Vec<Option<Index>>,
    now: Vec<Option<Index>>,
}

impl Pairs {
    fn find(then: &[Directory], now: &[Directory]) -> Self {
        let mut pairs = Self {
            then: vec![None; now.len()],
            now: vec![None; then.len()],
        };
        if then.is_empty() || now.is_empty() {
            return pairs;
        }
        pairs.join(0, 0);
        let is_here = |directory: &Directory| directory.state != State::Mount;
        let known =
            |directory: &Directory| directory.birth != Birth::default() && is_here(directory);
        let inodes: HashMap<(u64, Birth), Index> = (0..)
            .zip(then)
            .skip(1)
            .filter(|(_, directory)| known(directory))
            .map(|(index, directory)| ((directory.inode, directory.birth), index))
            .collect();
        for (index, directory) in (0..).zip(now).skip(1) {
            if known(directory)
                && let Some(&old) = inodes.get(&(directory.inode, directory.birth))
                && pairs.now[old as usize].is_none()
            {
                pairs.join(old, index);
            }
        }
        let names: HashMap<(Index, &[u8]), Index> = (0..)
            .zip(then)
            .filter(|&(index, _)| pairs.now[index as usize].is_none())
            .map(|(index, directory)| ((directory.parent, &directory.name[..]), index))
            .collect();
        for (index, directory) in (0..).zip(now) {
            if pairs.then[index as usize].is_none()
                && let Some(parent) = pairs.then[directory.parent as usize]
                && let Some(&old) = names.get(&(parent, &directory.name[..]))
            {
                pairs.join(old, index);
            }
        }
        pairs
    }

    fn join(&mut self, then: Index, now: Index) {
        self.then[now as usize] = Some(then);
        self.now[then as usize] = Some(now);
    }
}

fn is_known(directory: &Directory) -> bool {
    matches!(directory.state, State::Read | State::Cloud)
}

/// The directories whose content is not known on both sides, with everything
/// below them.
struct Closed {
    then: Vec<bool>,
    now: Vec<bool>,
}

impl Closed {
    fn find(then: &[Directory], now: &[Directory], pairs: &Pairs) -> Self {
        let mut closed = Self {
            then: then.iter().map(|directory| !is_known(directory)).collect(),
            now: now.iter().map(|directory| !is_known(directory)).collect(),
        };
        loop {
            // A directory can have moved out of a closed one, so both sides are
            // repeated until neither closes anything on the other.
            let more = spread(then, &pairs.now, &mut closed.then, &closed.now)
                | spread(now, &pairs.then, &mut closed.now, &closed.then);
            if !more {
                return closed;
            }
        }
    }
}

fn spread(
    directories: &[Directory],
    others: &[Option<Index>],
    closed: &mut [bool],
    closed_others: &[bool],
) -> bool {
    let mut more = false;
    for (index, directory) in directories.iter().enumerate() {
        let is_closed = closed[directory.parent as usize]
            || others[index].is_some_and(|other| closed_others[other as usize]);
        if is_closed && !closed[index] {
            closed[index] = true;
            more = true;
        }
    }
    more
}

/// Adds the small files with several names to the directory they count in now.
/// One that is not found on the other side was or is among the small files with
/// one name there, mostly in the same directory, and then nothing changes.
fn add_links(then: &Tree, now: &Tree, places: &[Index], closed: &Closed, nodes: &mut [Node<'_>]) {
    let mut before: HashMap<u64, (Index, u64)> = then
        .links
        .iter()
        .map(|link| (link.inode, (link.directory, link.bytes)))
        .collect();
    for link in &now.links {
        let old = before.remove(&link.inode);
        let is_closed = closed.now[link.directory as usize]
            || old.is_some_and(|(directory, _)| closed.then[directory as usize]);
        if !is_closed {
            nodes[link.directory as usize].own += Change {
                then: old.map_or(0, |(_, bytes)| bytes),
                now: link.bytes,
            };
        }
    }
    for (directory, bytes) in before.into_values() {
        if !closed.then[directory as usize] {
            let place = places[directory as usize] as usize;
            nodes[place].own += Change {
                then: bytes,
                now: 0,
            };
        }
    }
}

fn files<'a>(
    then: &'a Tree,
    now: &'a Tree,
    pairs: &Pairs,
    places: &[Index],
    closed: &Closed,
) -> (Vec<Item<'a>>, Vec<Moved>) {
    let mut inodes = HashMap::new();
    let mut names = HashMap::new();
    for (index, file) in then.files.iter().enumerate() {
        if file.birth != Birth::default() {
            inodes.insert((file.inode, file.birth), index);
        }
        names.insert((file.directory, &file.name[..]), index);
    }
    let mut is_left = vec![true; then.files.len()];
    let mut olds: Vec<Option<usize>> = now
        .files
        .iter()
        .map(|file| inodes.get(&(file.inode, file.birth)).copied())
        .map(|old| old.filter(|&old| std::mem::take(&mut is_left[old])))
        .collect();
    for (file, old) in now.files.iter().zip(&mut olds) {
        if old.is_none()
            && let Some(directory) = pairs.then[file.directory as usize]
            && let Some(&index) = names.get(&(directory, &file.name[..]))
            && std::mem::take(&mut is_left[index])
        {
            *old = Some(index);
        }
    }
    let mut items = Vec::new();
    let mut moved = Vec::new();
    for (index, (file, old)) in now.files.iter().zip(&olds).enumerate() {
        let old = old.map(|old| &then.files[old]);
        let is_closed = closed.now[file.directory as usize]
            || old.is_some_and(|old| closed.then[old.directory as usize]);
        if is_closed {
            continue;
        }
        items.push(Item {
            directory: file.directory,
            name: &file.name,
            then: old.map(|old| old.bytes),
            now: Some(file.bytes),
            index: Some(index),
        });
        if let Some(old) = old
            && !(old.has_more_names || file.has_more_names)
            && (places[old.directory as usize] != file.directory || old.name != file.name)
        {
            let path = |tree: &Tree, file: &File| join(&tree.path(file.directory), &file.name);
            moved.push(Moved {
                from: path(then, old),
                to: path(now, file),
                bytes: file.bytes,
            });
        }
    }
    for (file, _) in then
        .files
        .iter()
        .zip(&is_left)
        .filter(|&(_, &is_left)| is_left)
    {
        if !closed.then[file.directory as usize] {
            items.push(Item {
                directory: places[file.directory as usize],
                name: &file.name,
                then: Some(file.bytes),
                now: None,
                index: None,
            });
        }
    }
    (items, moved)
}

/// The directories that are elsewhere now, and not the ones that came along in
/// them.
fn moved_directories(
    then: &Tree,
    now: &Tree,
    pairs: &Pairs,
    closed: &Closed,
    nodes: &[Node<'_>],
) -> Vec<Moved> {
    let moved = (0..).zip(&pairs.then).skip(1).filter_map(|(index, &old)| {
        let old = old?;
        let was = &then.directories[old as usize];
        let is = &now.directories[index as usize];
        let is_moved = pairs.now[was.parent as usize] != Some(is.parent) || was.name != is.name;
        (is_moved && !closed.now[index as usize]).then(|| Moved {
            from: then.path(old),
            to: now.path(index),
            bytes: nodes[index as usize].whole.now,
        })
    });
    moved.collect()
}

#[cfg(test)]
mod tests;
