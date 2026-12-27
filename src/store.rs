//! The directory with the snapshots of one user.

use std::collections::HashSet;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use rustix::fs::fstatvfs;

use crate::snapshot::{self, Header, Unusable};
use crate::text::size;
use crate::tree::{Moment, Tree};
use crate::when::timestamp;

const ENDING: &str = "snapshot";
/// What a run that was killed can leave behind starts with this.
const UNFINISHED: &str = ".unfinished-";
/// The last runs, which are kept whatever day they are from.
const LAST: usize = 3;
/// All snapshots together take no more, except when one alone does.
const MOST_BYTES: u64 = 1_000_000_000;
/// The free space has to be this many times the size of a new snapshot.
const ROOM: u64 = 10;
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(crate) struct Store {
    directory: PathBuf,
}

#[derive(Debug)]
pub(crate) struct Saved {
    pub(crate) file: PathBuf,
    pub(crate) header: Header,
    pub(crate) bytes: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Listed {
    /// The newest first.
    pub(crate) snapshots: Vec<Saved>,
    pub(crate) unusable: Vec<(PathBuf, Unusable)>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum NotSaved {
    #[error("only {} is free, and a snapshot takes {}", size(*.free), size(*.needed))]
    NoRoom { free: u64, needed: u64 },
    #[error("another run has been saving for too long")]
    Busy,
    #[error("stopped")]
    Stopped,
    #[error("the directory for snapshots belongs to another user")]
    NotOurs,
    #[error("{0}")]
    System(#[from] io::Error),
}

/// Where the snapshots are, for the user and the environment that are given.
///
/// `sudo` can leave the home of somebody else in place. Snapshots of the whole
/// disk do not belong there, so root then uses its own.
pub(crate) fn locate(
    environment: impl Fn(&str) -> Option<PathBuf>,
    is_root: bool,
    is_ours: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let absolute = |name| environment(name).filter(|path| path.is_absolute());
    let is_usable = |path: &PathBuf| !is_root || is_ours(path);
    if let Some(state) = absolute("XDG_STATE_HOME").filter(is_usable) {
        return Some(state.join("diskgrew"));
    }
    let home = absolute("HOME").filter(is_usable);
    let home = home.or_else(|| is_root.then(|| PathBuf::from(HOME_OF_ROOT)))?;
    Some(home.join(BELOW_HOME).join("diskgrew"))
}

#[cfg(target_os = "macos")]
const HOME_OF_ROOT: &str = "/var/root";
#[cfg(target_os = "macos")]
const BELOW_HOME: &str = "Library/Application Support";
#[cfg(target_os = "linux")]
const HOME_OF_ROOT: &str = "/root";
#[cfg(target_os = "linux")]
const BELOW_HOME: &str = ".local/state";

impl Store {
    /// The one of the user that runs the program.
    pub(crate) fn of_user() -> Option<Self> {
        let user = rustix::process::geteuid();
        let owner = |path: &Path| path.metadata().map(|of| of.uid());
        // A directory that is not there yet belongs to whoever has the one that
        // it will be in.
        let is_ours = |path: &Path| {
            path.ancestors()
                .find_map(|path| owner(path).ok())
                .is_some_and(|owner| owner == user.as_raw())
        };
        let environment = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let directory = locate(environment, user.is_root(), is_ours)?;
        Some(Self { directory })
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn list(&self) -> io::Result<Listed> {
        let mut listed = Listed::default();
        let entries = match self.directory.read_dir() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(listed),
            entries => entries?,
        };
        for entry in entries {
            let file = entry?.path();
            if file.extension().is_none_or(|ending| ending != ENDING) {
                continue;
            }
            let opened =
                File::open(&file).and_then(|opened| Ok((opened.metadata()?.len(), opened)));
            let header = opened
                .map_err(Unusable::Unreadable)
                .and_then(|(bytes, opened)| Ok((bytes, snapshot::read_header(opened)?)));
            match header {
                Ok((bytes, header)) => listed.snapshots.push(Saved {
                    file,
                    header,
                    bytes,
                }),
                // Another run has just removed it.
                Err(Unusable::Unreadable(error)) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => listed.unusable.push((file, error)),
            }
        }
        listed
            .snapshots
            .sort_by_key(|saved| std::cmp::Reverse(saved.header.at));
        listed.unusable.sort_by(|one, other| one.0.cmp(&other.0));
        Ok(listed)
    }

    /// Writes a snapshot and removes the ones that are no longer needed. Returns
    /// the size of the new one. While another run saves, it waits, unless it has
    /// to stop.
    pub(crate) fn save(
        &self,
        header: &Header,
        tree: &Tree,
        days: usize,
        should_stop: &dyn Fn() -> bool,
    ) -> Result<u64, NotSaved> {
        let content = snapshot::write(header, tree)?;
        let needed = content.len() as u64;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.directory)?;
        let directory = File::open(&self.directory)?;
        if directory.metadata()?.uid() != rustix::process::geteuid().as_raw() {
            return Err(NotSaved::NotOurs);
        }
        lock(&directory, should_stop)?;
        self.clean();
        let space = fstatvfs(directory.as_fd()).map_err(io::Error::from)?;
        let free = space.f_bavail.saturating_mul(space.f_frsize);
        if free / ROOM < needed {
            return Err(NotSaved::NoRoom { free, needed });
        }
        let unfinished = self
            .directory
            .join(format!("{UNFINISHED}{}", std::process::id()));
        let result = self.write(&unfinished, &content, header);
        if result.is_err() {
            // What is left of it is of no use, and the next run tries again.
            let _ = std::fs::remove_file(&unfinished);
        }
        result?;
        directory.sync_all()?;
        self.prune(header, days)?;
        Ok(needed)
    }

    fn write(&self, unfinished: &Path, content: &[u8], header: &Header) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(unfinished)?;
        file.write_all(content)?;
        file.sync_all()?;
        // Two runs can start within the smallest step of the clock.
        let (path, process) = (checksum(&header.path), std::process::id());
        let name = format!("{}-{path:08x}-{process}.{ENDING}", header.at);
        std::fs::rename(unfinished, self.directory.join(name))
    }

    /// Removes what killed runs left. Nobody else writes while this one holds
    /// the lock.
    fn clean(&self) {
        let entries = self.directory.read_dir().into_iter().flatten().flatten();
        let is_unfinished =
            |name: &std::ffi::OsStr| name.as_encoded_bytes().starts_with(UNFINISHED.as_bytes());
        for entry in entries.filter(|entry| is_unfinished(&entry.file_name())) {
            // The next run tries again.
            let _ = std::fs::remove_file(entry.path());
        }
    }

    fn prune(&self, newest: &Header, days: usize) -> io::Result<()> {
        let snapshots = self.list()?.snapshots;
        let same = snapshots
            .iter()
            .filter(|saved| saved.header.path == newest.path);
        let (files, moments): (Vec<_>, Vec<_>) =
            same.map(|saved| (&saved.file, saved.header.at)).unzip();
        let mut surplus: HashSet<&PathBuf> = surplus(&moments, days, &TimeZone::system())
            .into_iter()
            .map(|index| files[index])
            .collect();
        let left = snapshots
            .iter()
            .filter(|saved| !surplus.contains(&saved.file));
        let sizes = left.map(|saved| (&saved.file, saved.bytes, saved.header == *newest));
        surplus.extend(too_much(&sizes.collect::<Vec<_>>(), MOST_BYTES));
        for file in surplus {
            std::fs::remove_file(file)?;
        }
        Ok(())
    }
}

fn lock(directory: &File, should_stop: &dyn Fn() -> bool) -> Result<(), NotSaved> {
    let start = Instant::now();
    loop {
        match directory.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if should_stop() => return Err(NotSaved::Stopped),
            Err(TryLockError::WouldBlock) if start.elapsed() < PATIENCE => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::WouldBlock) => return Err(NotSaved::Busy),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

/// Which snapshots of one path are not needed, of which `moments` holds the
/// newest first: all but the last few and the last one of each day.
fn surplus(moments: &[Moment], days: usize, zone: &TimeZone) -> Vec<usize> {
    let mut kept: Vec<Date> = Vec::new();
    let mut surplus = Vec::new();
    for (index, &moment) in moments.iter().enumerate() {
        let day = timestamp(moment).to_zoned_datetime(zone.clone()).date();
        let is_last_of_day = kept.last() != Some(&day);
        if is_last_of_day && kept.len() < days {
            kept.push(day);
        } else if index >= LAST {
            surplus.push(index);
        }
    }
    surplus
}

/// Which files do not fit, of which `files` holds the newest first, with their
/// sizes and whether each was made just now. That one always stays.
fn too_much<T: Copy>(files: &[(T, u64, bool)], most: u64) -> Vec<T> {
    let mut total = 0_u64;
    let mut surplus = Vec::new();
    for &(file, bytes, is_new) in files {
        total = total.saturating_add(bytes);
        if total > most && !is_new {
            surplus.push(file);
        }
    }
    surplus
}

/// Whether a snapshot that cannot be read can be one of a path or of a directory
/// above it, by the name of its file.
pub(crate) fn may_be_of(file: &Path, path: &Path) -> bool {
    let name = file
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let sum = name.split('-').nth(1);
    let sum = sum.and_then(|sum| u32::from_str_radix(sum, 16).ok());
    sum.is_none_or(|sum| {
        path.ancestors()
            .any(|path| checksum(path.as_os_str().as_encoded_bytes()) == sum)
    })
}

/// The snapshot from around a moment.
pub(crate) fn closest<'a>(
    snapshots: impl Iterator<Item = &'a Saved>,
    since: Moment,
    now: Moment,
) -> Option<&'a Saved> {
    let past = snapshots.filter(|saved| saved.header.at < now);
    past.min_by_key(|saved| saved.header.at.abs_diff(since))
}

/// The one to compare with: the closest, when it is off by at most a quarter of
/// the time since then.
pub(crate) fn nearest<'a>(
    snapshots: impl Iterator<Item = &'a Saved>,
    since: Moment,
    now: Moment,
) -> Option<&'a Saved> {
    let most = now.abs_diff(since) / 4;
    closest(snapshots, since, now).filter(|saved| saved.header.at.abs_diff(since) <= most)
}

/// Tells the paths of snapshots apart in their file names.
fn checksum(path: &[u8]) -> u32 {
    let mut sum = flate2::Crc::new();
    sum.update(path);
    sum.sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::Space;
    use crate::tree::Birth;

    const HOUR: Moment = 3_600_000_000_000;
    const DAY: Moment = 24 * HOUR;

    fn saved(at: Moment) -> Saved {
        Saved {
            file: PathBuf::new(),
            header: Header {
                path: Vec::new(),
                at,
                disk: Vec::new(),
                space: Space {
                    size: 0,
                    free: 0,
                    used: 0,
                },
                inode: 2,
                birth: Birth(1),
                files: 0,
                deleted: None,
            },
            bytes: 0,
        }
    }

    fn found(snapshots: &[Moment], since: Moment, now: Moment) -> Option<Moment> {
        let snapshots: Vec<Saved> = snapshots.iter().copied().map(saved).collect();
        nearest(snapshots.iter(), since, now).map(|saved| saved.header.at)
    }

    #[test]
    fn compares_with_a_snapshot_from_around_the_moment() {
        assert_eq!(
            found(&[99 * DAY, 94 * DAY, 92 * DAY], 93 * DAY + HOUR, 100 * DAY),
            Some(94 * DAY)
        );
        assert_eq!(found(&[99 * DAY], 93 * DAY, 100 * DAY), None);
        assert_eq!(found(&[80 * DAY], 93 * DAY, 100 * DAY), None);
        assert_eq!(found(&[], 93 * DAY, 100 * DAY), None);
        assert_eq!(found(&[101 * DAY], 99 * DAY, 100 * DAY), None);
    }

    #[test]
    fn a_snapshot_from_the_future_is_no_past() {
        // The clock was wrong then, or is now.
        let snapshots = [saved(101 * DAY), saved(50 * DAY)];
        let closest = closest(snapshots.iter(), 99 * DAY, 100 * DAY);
        assert_eq!(closest.map(|saved| saved.header.at), Some(50 * DAY));
    }

    fn kept(moments: &[Moment], days: usize) -> Vec<Moment> {
        let surplus = surplus(moments, days, &TimeZone::UTC);
        let kept = (0..moments.len()).filter(|index| !surplus.contains(index));
        kept.map(|index| moments[index] / HOUR).collect()
    }

    #[test]
    fn keeps_the_last_runs_and_the_last_of_each_day() {
        let day = |day: Moment, hour: Moment| day * DAY + hour * HOUR;
        let moments = [
            day(5, 9),
            day(5, 8),
            day(5, 7),
            day(5, 6),
            day(4, 20),
            day(4, 10),
            day(2, 12),
            day(1, 3),
        ];
        assert_eq!(kept(&moments, 30), [129, 128, 127, 116, 60, 27]);
        assert_eq!(kept(&moments, 2), [129, 128, 127, 116]);
        assert_eq!(kept(&moments[..2], 1), [129, 128]);
        assert_eq!(kept(&[], 1), [0; 0]);
    }

    #[test]
    fn the_new_snapshot_stays_however_large_it_is() {
        let files = [("late", 6, false), ("new", 9, true), ("old", 1, false)];
        assert_eq!(too_much(&files, 10), ["old"]);
        assert_eq!(too_much(&files, 5), ["late", "old"]);
        assert_eq!(too_much(&files, 16), [""; 0]);
    }

    #[test]
    fn the_name_of_a_file_tells_which_path_it_is_of() {
        let file = |path: &str| format!("/s/12-{:08x}-7.snapshot", checksum(path.as_bytes()));
        let may_be = |of: &str, path: &str| may_be_of(Path::new(&file(of)), Path::new(path));
        assert!(may_be("/srv/a", "/srv/a") && may_be("/", "/srv/a"));
        assert!(!may_be("/srv/a", "/srv") && !may_be("/home", "/srv"));
        assert!(may_be_of(
            Path::new("/s/renamed.snapshot"),
            Path::new("/srv")
        ));
    }

    fn located(environment: &[(&str, &str)], is_root: bool, ours: &[&str]) -> Option<String> {
        let find = |name: &str| {
            let found = environment.iter().find(|(known, _)| *known == name);
            found.map(|(_, path)| PathBuf::from(path))
        };
        let is_ours = |path: &Path| ours.iter().any(|ours| path == Path::new(ours));
        let directory = locate(find, is_root, is_ours)?;
        directory.to_str().map(str::to_owned)
    }

    #[test]
    fn uses_the_directory_of_the_user() {
        let home = ("HOME", "/home/anna");
        let state = ("XDG_STATE_HOME", "/state");
        assert_eq!(
            located(&[home, state], false, &[]).unwrap(),
            "/state/diskgrew"
        );
        let relative = ("XDG_STATE_HOME", "state");
        let own = format!("/home/anna/{BELOW_HOME}/diskgrew");
        assert_eq!(located(&[home, relative], false, &[]).unwrap(), own);
        assert_eq!(located(&[], false, &[]), None);
    }

    #[test]
    fn root_leaves_the_home_of_somebody_else_alone() {
        let root = format!("{HOME_OF_ROOT}/{BELOW_HOME}/diskgrew");
        let environment = [
            ("HOME", "/home/anna"),
            ("XDG_STATE_HOME", "/home/anna/state"),
        ];
        assert_eq!(located(&environment, true, &[]).unwrap(), root);
        assert_eq!(located(&[], true, &[]).unwrap(), root);
        let own = [("HOME", "/other/root")];
        let expected = format!("/other/root/{BELOW_HOME}/diskgrew");
        assert_eq!(located(&own, true, &["/other/root"]).unwrap(), expected);
    }
}
