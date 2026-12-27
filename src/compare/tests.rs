use std::collections::BTreeMap;

use proptest::prelude::*;

use super::*;
use crate::rows::{Limits, choose};

const MB: u64 = 1_000_000;
const LIMITS: Limits = Limits {
    rows: 20,
    depth: usize::MAX,
};

/// A disk that only exists in memory. Every name points to an inode.
#[derive(Debug, Clone, Default)]
struct World {
    names: BTreeMap<String, u64>,
    /// What each inode takes. Directories are the ones without a size here.
    files: BTreeMap<u64, u64>,
    closed: Vec<u64>,
    last: u64,
}

impl World {
    fn new(names: &[(&str, u64)]) -> Self {
        let mut world = Self::default();
        world.names.insert(String::new(), 0);
        for &(name, bytes) in names {
            world.write(name, bytes);
        }
        world
    }

    fn inode(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Makes a file, with the directories on the way to it.
    fn write(&mut self, name: &str, bytes: u64) {
        let ends = name.match_indices('/').map(|(end, _)| end);
        for end in ends {
            if !self.names.contains_key(&name[..end]) {
                let inode = self.inode();
                self.names.insert(name[..end].to_owned(), inode);
            }
        }
        let inode = self.inode();
        self.names.insert(name.to_owned(), inode);
        self.files.insert(inode, bytes);
    }

    fn grow(&mut self, name: &str, bytes: u64) {
        let inode = self.names[name];
        self.files.insert(inode, bytes);
    }

    fn link(&mut self, from: &str, to: &str) {
        let inode = self.names[from];
        self.names.insert(to.to_owned(), inode);
    }

    fn remove(&mut self, name: &str) {
        let below = format!("{name}/");
        self.names
            .retain(|other, _| other != name && !other.starts_with(&below));
    }

    fn rename(&mut self, from: &str, to: &str) {
        let below = format!("{from}/");
        let names = std::mem::take(&mut self.names);
        self.names = names
            .into_iter()
            .map(|(name, inode)| match name.strip_prefix(from) {
                Some("") => (to.to_owned(), inode),
                Some(rest) if name.starts_with(&below) => (format!("{to}{rest}"), inode),
                _ => (name, inode),
            })
            .collect();
    }

    fn close(&mut self, name: &str) {
        self.closed.push(self.names[name]);
    }

    /// What a scan finds.
    fn tree(&self) -> Tree {
        let mut tree = Tree::default();
        let mut indexes: BTreeMap<&str, Index> = BTreeMap::new();
        let mut files: BTreeMap<u64, Vec<(Index, &str)>> = BTreeMap::new();
        for (name, &inode) in &self.names {
            let (parent, last) = name.rsplit_once('/').unwrap_or(("", name));
            let parent = indexes.get(parent).copied().unwrap_or(0);
            let is_closed = |index: Index| tree.directories[index as usize].state != State::Read;
            if self.files.contains_key(&inode) {
                if !is_closed(parent) {
                    files.entry(inode).or_default().push((parent, last));
                }
                continue;
            }
            if parent != 0 && is_closed(parent) {
                indexes.insert(name, parent);
                continue;
            }
            indexes.insert(name, Index::try_from(tree.directories.len()).unwrap());
            tree.directories.push(Directory {
                parent,
                name: last.as_bytes().into(),
                inode,
                birth: Birth(1),
                own: 4096,
                small: Sum::default(),
                state: if self.closed.contains(&inode) {
                    State::Unreadable
                } else {
                    State::Read
                },
            });
        }
        for (inode, names) in files {
            let rank = |&(directory, name): &(Index, &str)| {
                (tree.directories[directory as usize].inode, name.to_owned())
            };
            let &(directory, name) = names.iter().min_by_key(|name| rank(name)).unwrap();
            let bytes = self.files[&inode];
            if bytes >= MB {
                tree.files.push(File {
                    directory,
                    name: name.as_bytes().into(),
                    inode,
                    birth: Birth(1),
                    bytes,
                    has_more_names: names.len() > 1,
                });
            } else if names.len() > 1 {
                tree.links.push(crate::tree::Link {
                    directory,
                    inode,
                    bytes,
                });
            } else {
                tree.directories[directory as usize].small += Sum::file(bytes);
            }
        }
        tree
    }
}

/// The rows as text, after a sign.
fn shown(then: &World, now: &World) -> Vec<String> {
    let (then, now) = (then.tree(), now.tree());
    let comparison = compare(&then, &now);
    let mut text = Vec::new();
    for (sign, direction) in [("+", Direction::Grew), ("-", Direction::Shrank)] {
        let rows = comparison.rows(direction, |nodes, items| choose(nodes, items, LIMITS));
        for row in &rows.shown {
            let past = comparison.past(row.what, |_| true);
            let path = String::from_utf8_lossy(&row.path);
            text.push(format!("{sign}{} /{path} {past:?}", row.sum.bytes));
        }
    }
    for Moved { from, to, bytes } in &comparison.moved {
        let [from, to] = [from, to].map(|path| String::from_utf8_lossy(path));
        text.push(format!("{bytes} /{from} to /{to}"));
    }
    text
}

fn change(then: &World, change: impl Fn(&mut World)) -> Vec<String> {
    let mut now = then.clone();
    change(&mut now);
    shown(then, &now)
}

const NOTHING: [&str; 0] = [];

#[test]
fn nothing_changed_is_nothing() {
    let then = World::new(&[("a/b/large", 5 * MB), ("a/small", 10)]);
    assert_eq!(change(&then, |_| {}), NOTHING);
}

#[test]
fn a_large_file_that_grew_is_named() {
    let then = World::new(&[("log/debug", 5 * MB), ("log/other", 5 * MB)]);
    let rows = change(&then, |now| now.grow("log/debug", 9 * MB));
    assert_eq!(
        rows,
        ["+4000000 /log/debug Changed(Change { then: 5000000, now: 9000000 })"]
    );
}

#[test]
fn a_new_directory_and_one_that_is_gone_are_named() {
    let then = World::new(&[("old/a", 3 * MB), ("old/b", 3 * MB)]);
    let rows = change(&then, |now| {
        now.remove("old");
        now.write("new/a", 2 * MB);
        now.write("new/b", 2 * MB);
    });
    assert_eq!(
        rows,
        ["+4004096 /new New(4004096)", "-6004096 /old Gone(6004096)"]
    );
}

#[test]
fn a_moved_directory_is_no_growth() {
    let then = World::new(&[("a/data/large", 5 * MB), ("a/data/small", 10), ("b/x", 1)]);
    let rows = change(&then, |now| now.rename("a/data", "b/moved"));
    assert_eq!(rows, ["5004106 /a/data to /b/moved"]);
}

#[test]
fn growth_inside_a_moved_directory_is_growth() {
    let then = World::new(&[("a/data/large", 5 * MB), ("b/x", 1)]);
    let rows = change(&then, |now| {
        now.rename("a/data", "b/moved");
        now.grow("b/moved/large", 7 * MB);
    });
    assert_eq!(
        rows[0],
        "+2000000 /b/moved/large Changed(Change { then: 5000000, now: 7000000 })"
    );
    assert_eq!(rows.len(), 2);
}

#[test]
fn a_moved_file_is_no_growth() {
    let then = World::new(&[("log/now", 5 * MB)]);
    let rows = change(&then, |now| {
        now.rename("log/now", "log/before");
        now.write("log/now", 2 * MB);
    });
    assert_eq!(
        rows,
        [
            "+2000000 /log/now New(2000000)",
            "5000000 /log/now to /log/before"
        ]
    );
}

#[test]
fn a_file_that_is_written_anew_grew_by_the_difference() {
    let then = World::new(&[("db/data", 5 * MB)]);
    let rows = change(&then, |now| {
        now.remove("db/data");
        now.write("db/data", 6 * MB);
    });
    assert_eq!(
        rows,
        ["+1000000 /db/data Changed(Change { then: 5000000, now: 6000000 })"]
    );
}

#[test]
fn a_directory_that_is_made_anew_grew_by_the_difference() {
    let then = World::new(&[("site/modules/a", 1000), ("site/modules/b/c", 5 * MB)]);
    let rows = change(&then, |now| {
        now.remove("site/modules");
        now.write("site/modules/a", 1000);
        now.write("site/modules/b/c", 5 * MB);
        now.write("site/modules/b/d", 500);
    });
    assert_eq!(
        rows,
        ["+500 /site/modules/b Changed(Change { then: 5004096, now: 5004596 })"]
    );
}

#[test]
fn a_second_name_is_no_growth() {
    let then = World::new(&[("a/large", 5 * MB), ("a/small", 100), ("b/x", 1)]);
    let rows = change(&then, |now| {
        now.link("a/large", "b/large");
        now.link("a/small", "b/small");
    });
    assert_eq!(rows, NOTHING);
}

#[test]
fn a_copy_of_a_tree_with_hard_links_takes_its_directories() {
    let mut then = World::new(&[("daily.0/a", 100), ("daily.0/b", 5 * MB), ("daily.1/x", 0)]);
    then.link("daily.0/a", "daily.1/a");
    let rows = change(&then, |now| {
        now.rename("daily.0", "daily.2");
        let directory = now.inode();
        now.names.insert("daily.0".into(), directory);
        now.link("daily.2/a", "daily.0/a");
        now.link("daily.2/b", "daily.0/b");
    });
    assert_eq!(
        rows,
        ["+4096 /daily.0 New(4096)", "5004196 /daily.0 to /daily.2"]
    );
}

#[test]
fn a_file_that_is_no_longer_large_is_still_counted() {
    let then = World::new(&[("log/debug", 5 * MB)]);
    let rows = change(&then, |now| now.grow("log/debug", 1000));
    assert_eq!(
        rows,
        [
            "+1000 /log Changed(Change { then: 5004096, now: 5096 })",
            "-5000000 /log/debug Gone(5000000)"
        ]
    );
}

#[test]
fn a_directory_that_is_not_known_on_both_sides_counts_for_nothing() {
    let open = World::new(&[
        ("a/secret/large", 5 * MB),
        ("a/secret/deep/small", 10),
        ("a/b", 1),
    ]);
    let mut closed = open.clone();
    closed.close("a/secret");
    for (then, now) in [(&open, &closed), (&closed, &open)] {
        assert_eq!(shown(then, now), NOTHING);
        let (then, now) = (then.tree(), now.tree());
        assert_eq!(compare(&then, &now).unknown, [b"a/secret"]);
    }
    let now = closed.tree();
    assert_eq!(compare(&now, &now).unknown, [b""; 0]);
}

#[test]
fn a_mount_in_one_of_two_states_is_named_as_one() {
    for (content, hides) in [(&[][..], false), (&[("mnt/disk/large", 5 * MB)], true)] {
        let mut world = World::new(&[("mnt/a", 1)]);
        let inode = world.inode();
        world.names.insert("mnt/disk".to_owned(), inode);
        for &(name, bytes) in content {
            world.write(name, bytes);
        }
        let open = world.tree();
        world.names.retain(|name, _| !name.starts_with("mnt/disk/"));
        let mut mounted = world.tree();
        for directory in &mut mounted.directories {
            if *directory.name == *b"disk" {
                directory.state = State::Mount;
                directory.own = 0;
            }
        }
        for (then, now) in [(&open, &mounted), (&mounted, &open)] {
            let comparison = compare(then, now);
            assert_eq!(comparison.mounted, [b"mnt/disk"]);
            assert_eq!((comparison.unknown.len(), comparison.hides), (0, hides));
            let rows =
                comparison.rows(Direction::Grew, |nodes, items| choose(nodes, items, LIMITS));
            assert_eq!(rows.total.bytes, 0);
        }
    }
}

#[test]
fn what_moved_out_of_a_closed_directory_counts_for_nothing() {
    let then = World::new(&[("secret/deep/large", 5 * MB), ("a/b", 1)]);
    let mut now = then.clone();
    now.rename("secret/deep", "a/deep");
    now.close("secret");
    assert_eq!(shown(&then, &now), NOTHING);
}

#[test]
fn a_part_of_a_tree_is_a_tree() {
    let mut world = World::new(&[
        ("a/b/large", 5 * MB),
        ("a/b/c/small", 10),
        ("a/b/c/linked", 20),
        ("a/x", 3 * MB),
        ("b/large", 7 * MB),
    ]);
    world.link("a/b/c/linked", "a/b/linked");
    let tree = world.tree();
    let part = tree.below(b"a/b").unwrap();
    assert_eq!(part.total(), 5 * MB + 30 + 2 * 4096);
    assert_eq!(part.directories[0].inode, world.names["a/b"]);
    assert_eq!(part.path(1), b"c");
    assert_eq!((part.files.len(), part.links.len()), (1, 1));
    let mut mounted = tree.clone();
    let b = mounted
        .directories
        .iter()
        .position(|directory| *directory.name == *b"b");
    mounted.directories[b.unwrap()].state = State::Mount;
    assert_eq!(mounted.below(b"a/b"), None);
    assert_eq!(mounted.below(b"a/b/c"), None);
    assert_eq!(tree.below(b"a/large"), None);
    assert_eq!(tree.below(b""), None);
}

#[test]
fn an_inode_that_was_used_again_is_another_file() {
    let then = World::new(&[("a", 5 * MB)]).tree();
    let mut now = World::new(&[("b", 6 * MB)]).tree();
    now.files[0].birth = Birth(2);
    let comparison = compare(&then, &now);
    assert_eq!(comparison.moved, []);
    let rows = comparison.rows(Direction::Grew, |nodes, items| choose(nodes, items, LIMITS));
    assert_eq!(rows.total.bytes, 6 * MB);
}

#[derive(Debug, Clone)]
enum Step {
    Write(String, u64),
    Grow(prop::sample::Index, u64),
    Link(prop::sample::Index, String),
    Remove(prop::sample::Index),
    Rename(prop::sample::Index, String),
}

fn name() -> impl Strategy<Value = String> {
    prop::collection::vec("[a-c]", 1..4).prop_map(|parts| parts.join("/"))
}

fn size() -> impl Strategy<Value = u64> {
    prop_oneof![0..10_000_u64, (MB - 2)..(3 * MB)]
}

fn step() -> impl Strategy<Value = Step> {
    let any = any::<prop::sample::Index>;
    prop_oneof![
        3 => (name(), size()).prop_map(|(name, bytes)| Step::Write(name, bytes)),
        1 => (any(), size()).prop_map(|(name, bytes)| Step::Grow(name, bytes)),
        1 => (any(), name()).prop_map(|(from, to)| Step::Link(from, to)),
        1 => any().prop_map(Step::Remove),
        2 => (any(), name()).prop_map(|(from, to)| Step::Rename(from, to)),
    ]
}

impl World {
    /// Whether something new can be called this.
    fn is_free(&self, name: &str) -> bool {
        let parent = name.rsplit_once('/').map_or("", |(parent, _)| parent);
        let has_parent = self
            .names
            .get(parent)
            .is_some_and(|inode| !self.files.contains_key(inode));
        has_parent && !self.names.contains_key(name)
    }

    fn take(&mut self, step: &Step) {
        let names: Vec<String> = self.names.keys().skip(1).cloned().collect();
        let is_file = |world: &Self, name: &str| world.files.contains_key(&world.names[name]);
        match step {
            Step::Write(name, bytes) => {
                let ends = name.match_indices('/').map(|(end, _)| end);
                let is_blocked = ends.into_iter().any(|end| {
                    let inode = self.names.get(&name[..end]);
                    inode.is_some_and(|inode| self.files.contains_key(inode))
                });
                if !is_blocked && !self.names.contains_key(name) {
                    self.write(name, *bytes);
                }
            }
            _ if names.is_empty() => {}
            Step::Grow(name, bytes) => {
                let name = name.get(&names);
                if is_file(self, name) {
                    self.grow(name, *bytes);
                }
            }
            Step::Link(from, to) => {
                let from = from.get(&names);
                if is_file(self, from) && self.is_free(to) {
                    self.link(from, to);
                }
            }
            Step::Remove(name) => self.remove(name.get(&names)),
            Step::Rename(from, to) => {
                let from = from.get(&names);
                if self.is_free(to) && !to.starts_with(&format!("{from}/")) {
                    self.rename(from, to);
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn the_differences_add_up_to_the_real_one(
        before in prop::collection::vec(step(), 0..30),
        after in prop::collection::vec(step(), 0..30),
        rows in 1_usize..12,
        depth in 0_usize..4,
    ) {
        let mut world = World::new(&[]);
        for step in &before {
            world.take(step);
        }
        let then = world.tree();
        for step in &after {
            world.take(step);
        }
        let now = world.tree();
        let comparison = compare(&then, &now);
        let [grew, shrank] = [Direction::Grew, Direction::Shrank].map(|direction| {
            let found = comparison.rows(direction, |nodes, items| {
                choose(nodes, items, Limits { rows, depth })
            });
            let shown: Sum = found.shown.iter().map(|row| row.sum).sum();
            assert_eq!(shown.bytes + found.elsewhere.bytes, found.total.bytes);
            assert!(found.shown.len() <= rows);
            found.total.bytes
        });
        prop_assert_eq!(then.total() + grew, now.total() + shrank);
        let root = &comparison.nodes[0].whole;
        prop_assert_eq!((root.then, root.now), (then.total(), now.total()));
    }

    #[test]
    fn a_disk_that_is_only_ordered_anew_neither_grows_nor_shrinks(
        before in prop::collection::vec(step(), 0..30),
        moves in prop::collection::vec((any::<prop::sample::Index>(), name()), 0..10),
    ) {
        let mut world = World::new(&[]);
        for step in &before {
            world.take(step);
        }
        // A small file that moves alone looks like growth of one directory and
        // loss of another, because only its directory is recorded.
        world.files.retain(|_, bytes| *bytes >= MB);
        let world_files = world.files.clone();
        let names = world.names.clone();
        world.names.retain(|name, inode| {
            world_files.contains_key(inode) || names.keys().any(|other| other.starts_with(&format!("{name}/"))) || name.is_empty()
        });
        let then = world.tree();
        for (from, to) in moves {
            world.take(&Step::Rename(from, to));
        }
        let now = world.tree();
        let comparison = compare(&then, &now);
        for direction in [Direction::Grew, Direction::Shrank] {
            let rows = comparison.rows(direction, |nodes, items| choose(nodes, items, LIMITS));
            prop_assert_eq!(rows.total.bytes, 0);
        }
    }
}
