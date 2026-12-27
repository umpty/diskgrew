//! What the times of the files tell when nothing was recorded.

use crate::system::{Births, Entry};
use crate::tree::{Moment, Sum};

/// What happened to a file since the moment that is asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Age {
    Old,
    New,
    /// It was there, or nobody can tell, and it grew by at most its size.
    Changed,
    /// Only its name, owner or rights changed, as far as its times tell.
    Renamed,
    /// Its time of birth can be false. The order of the inodes decides.
    Unsure {
        was_modified: bool,
    },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock {
    since: Moment,
    births: Births,
}

impl Clock {
    pub(crate) fn new(since: Moment, births: Births) -> Self {
        Self { since, births }
    }

    pub(crate) fn is_ordered(self) -> bool {
        self.births == Births::Numbered
    }

    pub(crate) fn age(self, entry: &Entry<'_>) -> Age {
        let is_recent = |moment: Moment| moment > self.since;
        let Some(born) = entry.born else {
            let is_touched = is_recent(entry.changed) || is_recent(entry.modified);
            return if is_touched { Age::Changed } else { Age::Old };
        };
        let was_modified = is_recent(entry.modified);
        if is_recent(born) {
            Age::New
        } else if !is_recent(entry.changed) && !was_modified {
            Age::Old
        } else {
            match self.births {
                Births::Numbered => Age::Unsure { was_modified },
                Births::Claimed => Age::Changed,
                Births::Exact if was_modified => Age::Changed,
                Births::Exact => Age::Renamed,
            }
        }
    }
}

/// The inodes that tell old files from new ones where they are numbered in the
/// order of birth.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Numbers {
    /// The highest one that is certainly old. The time of the last change cannot
    /// be set, so what was not changed since then existed then.
    old: u64,
    /// The lowest one that is certainly new.
    new: Option<u64>,
}

impl Numbers {
    pub(crate) fn see(&mut self, entry: &Entry<'_>, clock: Clock) {
        if entry.changed <= clock.since {
            self.old = self.old.max(entry.inode);
        } else if entry.born.is_some_and(|born| born > clock.since) {
            self.merge(Self {
                old: 0,
                new: Some(entry.inode),
            });
        }
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.old = self.old.max(other.old);
        self.new = match (self.new, other.new) {
            (Some(one), Some(other)) => Some(one.min(other)),
            (one, other) => one.or(other),
        };
    }

    pub(crate) fn decide(self, age: Age, inode: u64) -> Age {
        let Age::Unsure { was_modified } = age else {
            return age;
        };
        if inode > self.old && self.new.is_some_and(|new| inode > new) {
            Age::New
        } else if inode > self.old || was_modified {
            Age::Changed
        } else {
            Age::Renamed
        }
    }
}

/// A file that is not large and whose age is not known yet.
#[derive(Debug)]
pub(crate) struct Doubt {
    pub(crate) directory: u32,
    pub(crate) inode: u64,
    pub(crate) bytes: u64,
    pub(crate) age: Age,
}

/// What happened in a directory, large files left out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Recent {
    pub(crate) new: Sum,
    pub(crate) changed: Sum,
    pub(crate) renamed: Sum,
}

impl Recent {
    pub(crate) fn add(&mut self, age: Age, sum: Sum) {
        match age {
            Age::New => self.new += sum,
            Age::Changed => self.changed += sum,
            Age::Renamed => self.renamed += sum,
            Age::Old | Age::Unsure { .. } => {}
        }
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.new += other.new;
        self.changed += other.changed;
        self.renamed += other.renamed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::Kind;

    const SINCE: Moment = 100;

    fn entry(
        inode: u64,
        born: Option<Moment>,
        modified: Moment,
        changed: Moment,
    ) -> Entry<'static> {
        Entry {
            name: b"name",
            kind: Kind::File,
            is_mount: false,
            device: 1,
            inode,
            names: 1,
            bytes: 1,
            can_share: false,
            born,
            modified,
            changed,
        }
    }

    fn age(births: Births, born: Option<Moment>, modified: Moment, changed: Moment) -> Age {
        Clock::new(SINCE, births).age(&entry(1, born, modified, changed))
    }

    #[test]
    fn a_true_time_of_birth_decides() {
        let age = |born, modified, changed| age(Births::Exact, Some(born), modified, changed);
        assert_eq!(age(150, 150, 150), Age::New);
        assert_eq!(age(150, 10, 150), Age::New);
        assert_eq!(age(50, 150, 150), Age::Changed);
        assert_eq!(age(50, 60, 150), Age::Renamed);
        assert_eq!(age(50, 60, 100), Age::Old);
    }

    #[test]
    fn without_a_time_of_birth_a_new_file_looks_like_a_changed_one() {
        assert_eq!(age(Births::Exact, None, 10, 150), Age::Changed);
        assert_eq!(age(Births::Exact, None, 10, 90), Age::Old);
    }

    #[test]
    fn a_time_of_birth_that_programs_set_proves_only_that_a_file_is_new() {
        assert_eq!(age(Births::Claimed, Some(150), 150, 150), Age::New);
        assert_eq!(age(Births::Claimed, Some(10), 10, 150), Age::Changed);
        let unsure = Age::Unsure {
            was_modified: false,
        };
        assert_eq!(age(Births::Numbered, Some(10), 10, 150), unsure);
    }

    #[test]
    fn the_order_of_inodes_tells_new_files_from_old_ones() {
        let clock = Clock::new(SINCE, Births::Numbered);
        let mut numbers = Numbers::default();
        for seen in [
            entry(10, Some(50), 50, 60),
            entry(40, Some(50), 50, 100),
            entry(50, Some(140), 140, 140),
            entry(45, Some(120), 120, 130),
            entry(60, Some(1), 1, 150),
        ] {
            numbers.see(&seen, clock);
        }
        let decide = |inode, was_modified| numbers.decide(Age::Unsure { was_modified }, inode);
        assert_eq!(decide(60, false), Age::New);
        assert_eq!(decide(42, false), Age::Changed);
        assert_eq!(decide(20, true), Age::Changed);
        assert_eq!(decide(20, false), Age::Renamed);
        assert_eq!(numbers.decide(Age::Old, 60), Age::Old);
    }

    #[test]
    fn a_false_late_birth_makes_no_old_file_new() {
        let clock = Clock::new(SINCE, Births::Numbered);
        let mut numbers = Numbers::default();
        numbers.see(&entry(5, Some(150), 150, 150), clock);
        numbers.see(&entry(90, Some(50), 50, 50), clock);
        assert_eq!(
            numbers.decide(
                Age::Unsure {
                    was_modified: false
                },
                80
            ),
            Age::Renamed
        );
    }
}
