//! Finds the few places that explain a total.
//!
//! It starts with everything in one row and divides the largest row, until each
//! one is a file, or a directory whose content is spread so widely that nothing
//! in it says more than the directory does.

use std::cmp::Reverse;

use crate::tree::{Index, ROOT, Sum, join, path};

/// A child that explains this much of its directory replaces it, in percent.
const NEARLY_ALL: u64 = 80;
/// Several directories replace the one they are in when each has this much of
/// it, in percent.
const A_PART: u64 = 15;
/// And together this much.
const MOST_OF_IT: u64 = 60;
/// A place with less than this part of what a row has on average goes to the
/// other places.
const LITTLE: u64 = 10;

/// A file or directory with what is counted in it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place<'a> {
    pub(crate) parent: Index,
    pub(crate) name: &'a [u8],
    pub(crate) sum: Sum,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) rows: usize,
    pub(crate) depth: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    /// Below the root, which is empty.
    pub(crate) path: Vec<u8>,
    pub(crate) sum: Sum,
    /// The directory, or the file by its place in the list.
    pub(crate) what: What,
    /// Whether other rows hold a part of this directory.
    pub(crate) is_rest: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum What {
    Directory(Index),
    File(usize),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Rows {
    pub(crate) total: Sum,
    /// The largest first.
    pub(crate) shown: Vec<Row>,
    /// What is in the total and in none of the rows.
    pub(crate) elsewhere: Sum,
}

struct Candidate {
    what: What,
    sum: Sum,
    depth: usize,
    /// How many of its children, from the largest on, have a row of their own.
    taken: usize,
    is_final: bool,
}

/// Chooses rows for the directories and files, of which `sum` holds what is in
/// a directory itself and not in the ones below it.
pub(crate) fn choose(directories: &[Place<'_>], files: &[Place<'_>], limits: Limits) -> Rows {
    let mut totals: Vec<Sum> = directories.iter().map(|directory| directory.sum).collect();
    for file in files {
        totals[file.parent as usize] += file.sum;
    }
    for index in (1..directories.len()).rev() {
        let total = totals[index];
        totals[directories[index].parent as usize] += total;
    }
    let Some(&total) = totals.first() else {
        return Rows::default();
    };
    let parts = u128::from(LITTLE) * limits.rows.max(1) as u128;
    let is_shown = |sum: Sum| sum.bytes > 0 && u128::from(sum.bytes) * parts >= total.bytes.into();
    let children = Children::new(directories, &totals, files);
    let mut chosen = vec![Candidate {
        what: What::Directory(ROOT),
        sum: total,
        depth: 0,
        taken: 0,
        is_final: false,
    }];
    while let Some(largest) = largest(&chosen, limits.depth, is_shown) {
        let candidate = &chosen[largest];
        let What::Directory(index) = candidate.what else {
            chosen[largest].is_final = true;
            continue;
        };
        let rest = &children.of(index)[candidate.taken..];
        let count = divide(rest, candidate.sum.bytes);
        let taken: Sum = rest[..count].iter().map(|child| child.sum).sum();
        let others = chosen
            .iter()
            .enumerate()
            .filter(|&(index, _)| index != largest);
        let others = others.filter(|(_, row)| is_shown(row.sum)).count();
        // The divided row stays when enough is left in it.
        let left = usize::from(is_shown(Sum {
            bytes: candidate.sum.bytes - taken.bytes,
            ..taken
        }));
        if count == 0 || others + count + left > limits.rows.max(1) {
            chosen[largest].is_final = true;
            continue;
        }
        let depth = candidate.depth + 1;
        let parts = rest[..count].iter().map(|child| Candidate {
            what: child.what,
            sum: child.sum,
            depth,
            taken: 0,
            is_final: false,
        });
        let parts: Vec<Candidate> = parts.collect();
        let divided = &mut chosen[largest];
        divided.sum.bytes -= taken.bytes;
        divided.sum.files -= taken.files;
        divided.taken += count;
        chosen.extend(parts);
    }
    let (rows, little): (Vec<_>, Vec<_>) = chosen.into_iter().partition(|row| is_shown(row.sum));
    let directory = |index| {
        path(index, |index| {
            let directory = &directories[index as usize];
            (directory.parent, directory.name)
        })
    };
    let mut rows: Vec<Row> = rows
        .into_iter()
        .map(|row| Row {
            path: match row.what {
                What::Directory(index) => directory(index),
                What::File(index) => join(&directory(files[index].parent), files[index].name),
            },
            sum: row.sum,
            what: row.what,
            is_rest: row.taken > 0,
        })
        .collect();
    rows.sort_by(|one, other| {
        (Reverse(one.sum.bytes), &one.path).cmp(&(Reverse(other.sum.bytes), &other.path))
    });
    Rows {
        total,
        shown: rows,
        elsewhere: little.iter().map(|row| row.sum).sum(),
    }
}

/// The row to divide next.
fn largest(chosen: &[Candidate], deepest: usize, is_shown: impl Fn(Sum) -> bool) -> Option<usize> {
    let open = chosen
        .iter()
        .enumerate()
        .filter(|(_, row)| !row.is_final && row.depth < deepest && is_shown(row.sum));
    // The first of two equal ones.
    open.max_by_key(|(index, row)| (row.sum.bytes, Reverse(*index)))
        .map(|(index, _)| index)
}

/// How many of the children, the largest first, say more than their directory.
fn divide(children: &[Child], whole: u64) -> usize {
    match children {
        [first, ..] if is_part(first.sum.bytes, NEARLY_ALL, whole) => 1,
        _ => {
            let is_heavy = |child: &&Child| is_part(child.sum.bytes, A_PART, whole);
            let heavy: Vec<&Child> = children.iter().take_while(is_heavy).collect();
            let sum: Sum = heavy.iter().map(|child| child.sum).sum();
            let has_directory = heavy
                .iter()
                .any(|child| matches!(child.what, What::Directory(_)));
            if has_directory && is_part(sum.bytes, MOST_OF_IT, whole) {
                heavy.len()
            } else {
                0
            }
        }
    }
}

fn is_part(part: u64, percent: u64, whole: u64) -> bool {
    u128::from(part) * 100 >= u128::from(whole) * u128::from(percent)
}

struct Child {
    parent: Index,
    what: What,
    sum: Sum,
}

/// The children of every directory that count for something, the largest first.
struct Children(Vec<Child>);

impl Children {
    fn new(directories: &[Place<'_>], totals: &[Sum], files: &[Place<'_>]) -> Self {
        let below_root = (ROOT..).zip(directories).zip(totals).skip(1);
        let directories = below_root.map(|((index, directory), &sum)| Child {
            parent: directory.parent,
            what: What::Directory(index),
            sum,
        });
        let files = files.iter().enumerate().map(|(index, file)| Child {
            parent: file.parent,
            what: What::File(index),
            sum: file.sum,
        });
        let mut children: Vec<Child> = directories
            .chain(files)
            .filter(|child| child.sum.bytes > 0)
            .collect();
        children.sort_by_key(|child| (child.parent, Reverse(child.sum.bytes)));
        Self(children)
    }

    fn of(&self, directory: Index) -> &[Child] {
        let start = self.0.partition_point(|child| child.parent < directory);
        let rest = &self.0[start..];
        &rest[..rest.partition_point(|child| child.parent == directory)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        rows: 10,
        depth: usize::MAX,
    };

    fn place(parent: Index, name: &str, bytes: u64) -> Place<'_> {
        Place {
            parent,
            name: name.as_bytes(),
            sum: Sum::file(bytes),
        }
    }

    /// The rows as text, with what is left over at the end.
    fn shown(directories: &[Place<'_>], files: &[Place<'_>], limits: Limits) -> Vec<String> {
        let rows = choose(directories, files, limits);
        let shown: Sum = rows.shown.iter().map(|row| row.sum).sum();
        assert_eq!(shown + rows.elsewhere, rows.total);
        let mut text: Vec<String> = rows
            .shown
            .iter()
            .map(|row| {
                let path = String::from_utf8_lossy(&row.path);
                let rest = if row.is_rest { " rest" } else { "" };
                format!("{} /{path}{rest}", row.sum.bytes)
            })
            .collect();
        if rows.elsewhere.bytes > 0 {
            text.push(format!("{} elsewhere", rows.elsewhere.bytes));
        }
        text
    }

    #[test]
    fn descends_to_what_explains_nearly_all() {
        let directories = [
            place(ROOT, "", 0),
            place(ROOT, "var", 5),
            place(1, "lib", 10),
            place(2, "docker", 1000),
        ];
        let rows = shown(&directories, &[], LIMITS);
        assert_eq!(rows, ["1000 /var/lib/docker", "15 elsewhere"]);
    }

    #[test]
    fn names_a_file_that_is_nearly_all_of_its_directory() {
        let directories = [place(ROOT, "", 0), place(ROOT, "log", 100)];
        let files = [place(1, "debug", 900)];
        let rows = shown(&directories, &files, LIMITS);
        assert_eq!(rows, ["900 /log/debug", "100 /log rest"]);
    }

    #[test]
    fn keeps_a_directory_whose_content_is_spread() {
        let mut directories = vec![place(ROOT, "", 0), place(ROOT, "layers", 0)];
        directories.extend((0..50).map(|_| place(1, "layer", 20)));
        assert_eq!(shown(&directories, &[], LIMITS), ["1000 /layers"]);
    }

    #[test]
    fn keeps_a_directory_of_a_few_large_files() {
        let directories = [place(ROOT, "", 0), place(ROOT, "models", 0)];
        let files = [place(1, "a", 300), place(1, "b", 300), place(1, "c", 300)];
        assert_eq!(shown(&directories, &files, LIMITS), ["900 /models"]);
    }

    #[test]
    fn divides_a_directory_over_a_few_others() {
        let directories = [
            place(ROOT, "", 0),
            place(ROOT, "home", 0),
            place(1, "anna", 400),
            place(1, "bob", 350),
            place(1, "carl", 30),
            place(ROOT, "srv", 200),
        ];
        let rows = shown(&directories, &[], LIMITS);
        assert_eq!(
            rows,
            [
                "400 /home/anna",
                "350 /home/bob",
                "200 /srv",
                "30 /home/carl"
            ]
        );
    }

    #[test]
    fn stays_within_the_limits() {
        let directories = [
            place(ROOT, "", 0),
            place(ROOT, "home", 0),
            place(1, "anna", 400),
            place(1, "bob", 350),
        ];
        let files = [place(ROOT, "swap", 300)];
        let few = Limits { rows: 2, ..LIMITS };
        assert_eq!(shown(&directories, &files, few), ["750 /home", "300 /swap"]);
        let one = Limits { rows: 1, ..LIMITS };
        assert_eq!(shown(&directories, &files, one), ["1050 /"]);
        let shallow = Limits { depth: 1, ..LIMITS };
        assert_eq!(
            shown(&directories, &files, shallow),
            ["750 /home", "300 /swap"]
        );
        let flat = Limits { depth: 0, ..LIMITS };
        assert_eq!(shown(&directories, &files, flat), ["1050 /"]);
    }

    #[test]
    fn a_long_way_down_takes_one_row() {
        let mut directories = vec![place(ROOT, "", 0)];
        directories.extend((0..30).map(|parent| place(parent, "down", 1)));
        directories.push(place(30, "bottom", 10_000));
        let rows = choose(&directories, &[], LIMITS);
        assert!(rows.shown[0].path.ends_with(b"/bottom"));
        assert_eq!((rows.shown.len(), rows.elsewhere.bytes), (1, 30));
    }

    #[test]
    fn nothing_gives_no_rows() {
        assert_eq!(choose(&[], &[], LIMITS), Rows::default());
        assert_eq!(shown(&[place(ROOT, "", 0)], &[], LIMITS), [""; 0]);
    }
}
