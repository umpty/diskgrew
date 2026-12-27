//! Finds what is known about an earlier moment.

use std::fs::File;
use std::os::unix::ffi::OsStrExt;

use crate::cli::{Failure, complain};
use crate::place::Place;
use crate::snapshot::{self, Header, Unusable};
use crate::store::{Saved, Store, closest, may_be_of, nearest};
use crate::text::escape;
use crate::tree::{Moment, ROOT, Tree};
use crate::when::Since;

/// The snapshots of a path and of the directories above it.
#[derive(Default)]
pub(crate) struct Snapshots {
    /// The newest first.
    saved: Vec<Saved>,
    /// Whether one could not be read.
    has_unusable: bool,
}

pub(crate) struct Past {
    /// The moment to compare with.
    pub(crate) since: Moment,
    /// What was there, when it was recorded.
    pub(crate) state: Option<(Header, Tree)>,
    /// Whether no damaged snapshot was in the way.
    pub(crate) is_what_was_asked: bool,
}

impl Snapshots {
    pub(crate) fn find(store: Option<&Store>, place: &Place) -> Self {
        let Some(store) = store else {
            return Self::default();
        };
        let listed = match store.list() {
            Ok(listed) => listed,
            Err(error) => {
                let directory = escape(store.directory().as_os_str().as_bytes());
                complain(&format!(
                    "cannot read the snapshots in {directory}: {error}"
                ));
                return Self {
                    has_unusable: true,
                    ..Self::default()
                };
            }
        };
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(place.path()));
        let mut has_unusable = false;
        for (file, error) in &listed.unusable {
            if may_be_of(file, path) {
                refuse(file, error);
                has_unusable = true;
            }
        }
        let mut saved = listed.snapshots;
        if !place.can_be_recognised() && saved.iter().any(|saved| saved.header.path == place.path())
        {
            complain(
                &"the snapshots of this path are not used: this disk has no identifier and no \
                  time of birth now, so they can be of another one",
            );
            has_unusable = true;
        }
        saved.retain(
            |Saved { header, .. }| match below(&header.path, place.path()) {
                Some([]) => place.is_same(&header.disk, header.inode, header.birth),
                above => above.is_some(),
            },
        );
        Self {
            saved,
            has_unusable,
        }
    }

    /// The moment of the snapshot of the path itself that is closest to `since`.
    pub(crate) fn closest(&self, since: Moment, now: Moment, place: &Place) -> Option<Moment> {
        let own = self
            .saved
            .iter()
            .filter(|saved| saved.header.path == place.path());
        closest(own, since, now).map(|saved| saved.header.at)
    }

    /// Reads the snapshot that fits the question, when there is one.
    pub(crate) fn load(&self, since: Since, now: Moment, place: &Place) -> Result<Past, Failure> {
        let mut left: Vec<&Saved> = self.saved.iter().collect();
        let mut is_what_was_asked = !self.has_unusable;
        loop {
            let found = match since {
                Since::At(moment) => nearest(left.iter().copied(), moment, now),
                Since::Last => left.iter().copied().find(|saved| saved.header.at < now),
            };
            let Some(saved) = found else {
                break;
            };
            match state(saved, place) {
                Ok(Some(state)) => {
                    return Ok(Past {
                        since: saved.header.at,
                        state: Some(state),
                        is_what_was_asked,
                    });
                }
                // The path was not there, or was something else.
                Ok(None) => {}
                Err(error) => {
                    refuse(&saved.file, &error);
                    is_what_was_asked = false;
                }
            }
            left.retain(|other| other.file != saved.file);
        }
        if let Since::At(since) = since {
            return Ok(Past {
                since,
                state: None,
                is_what_was_asked,
            });
        }
        let path = escape(place.path());
        complain(&format!("there is no snapshot of {path} yet"));
        Err(Failure::Told)
    }
}

pub(crate) fn refuse(file: &std::path::Path, error: &Unusable) {
    let file = escape(file.as_os_str().as_bytes());
    complain(&format!("cannot use the snapshot {file}: {error}"));
}

/// What a snapshot says about the path.
fn state(saved: &Saved, place: &Place) -> Result<Option<(Header, Tree)>, Unusable> {
    let file = File::open(&saved.file).map_err(Unusable::Unreadable)?;
    let (header, tree) = snapshot::read(file)?;
    let tree = match below(&header.path, place.path()) {
        Some([]) => Some(tree),
        Some(path) => tree.below(path),
        None => None,
    };
    let is_same = |tree: &Tree| {
        let root = &tree.directories[ROOT as usize];
        place.is_same(&header.disk, root.inode, root.birth)
    };
    Ok(tree.filter(is_same).map(|tree| (header, tree)))
}

/// What `path` is below `above`, which is empty when they are the same.
fn below<'a>(above: &[u8], path: &'a [u8]) -> Option<&'a [u8]> {
    let above = above.strip_suffix(b"/").unwrap_or(above);
    match path.strip_prefix(above)? {
        [] | [b'/'] => Some(&[]),
        [b'/', rest @ ..] => Some(rest),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_is_below_a_path() {
        for (above, path, expected) in [
            ("/", "/", Some("")),
            ("/", "/home/a", Some("home/a")),
            ("/home", "/home", Some("")),
            ("/home", "/home/a", Some("a")),
            ("/home", "/homes", None),
            ("/home/a", "/home", None),
            ("/srv", "/home", None),
        ] {
            let found = below(above.as_bytes(), path.as_bytes());
            assert_eq!(found, expected.map(str::as_bytes), "{above} {path}");
        }
    }
}
