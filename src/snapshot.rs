//! The file that holds the state of a disk at one moment.
//!
//! A line with the version, then one compressed stream: the header, the
//! directories, the large files and the small files with several names. Numbers
//! take as many bytes as they need, seven bits in each. The compression carries
//! a checksum.

use std::io::{self, BufRead, BufReader, Read, Write};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use crate::system::Space;
use crate::tree::{Birth, Directory, File, Index, Link, Moment, ROOT, State, Sum, Tree};

const START: &[u8] = b"diskgrew snapshot ";
const VERSION: &str = "1";
/// No name and no path in a snapshot is longer.
const LONGEST: u64 = 1 << 20;
/// More than any disk needs, and little enough to end.
const MOST_BYTES: u64 = 1 << 34;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) path: Vec<u8>,
    pub(crate) at: Moment,
    pub(crate) space: Space,
    /// What tells the disk from every other. Empty when the system did not know.
    pub(crate) disk: Vec<u8>,
    /// The inode and birth of the examined directory, which tell whether it is
    /// still the same one.
    pub(crate) inode: u64,
    pub(crate) birth: Birth,
    /// What all files take.
    pub(crate) files: u64,
    /// What deleted files took that were still in use, when that was asked.
    pub(crate) deleted: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Unusable {
    #[error("made by a newer diskgrew")]
    Newer,
    #[error("damaged")]
    Damaged,
    #[error("{0}")]
    Unreadable(io::Error),
}

impl From<io::Error> for Unusable {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::UnexpectedEof
            | io::ErrorKind::InvalidData
            | io::ErrorKind::InvalidInput => Self::Damaged,
            _ => Self::Unreadable(error),
        }
    }
}

fn write_header(header: &Header) -> io::Result<Vec<u8>> {
    let mut out = Writer(Vec::new());
    out.bytes(&header.path)?;
    out.signed(header.at)?;
    out.bytes(&header.disk)?;
    let Space { size, free, used } = header.space;
    for number in [
        size,
        free,
        used,
        header.inode,
        header.birth.0.into(),
        header.files,
        header.deleted.map_or(0, |bytes| bytes.saturating_add(1)),
    ] {
        out.number(number)?;
    }
    Ok(out.0)
}

fn checksum(bytes: &[u8]) -> u32 {
    let mut sum = flate2::Crc::new();
    sum.update(bytes);
    sum.sum()
}

pub(crate) fn write(header: &Header, tree: &Tree) -> io::Result<Vec<u8>> {
    let file = [START, VERSION.as_bytes(), b"\n"].concat();
    let mut out = Writer(GzEncoder::new(file, Compression::fast()));
    let start = write_header(header)?;
    out.bytes(&start)?;
    out.0.write_all(&checksum(&start).to_le_bytes())?;
    let mut inode = 0;
    out.count(tree.directories.len())?;
    for (index, directory) in (0..).zip(&tree.directories) {
        out.number(u64::from(index - directory.parent))?;
        out.bytes(&directory.name)?;
        out.after(&mut inode, directory.inode)?;
        out.0.write_all(&directory.birth.0.to_le_bytes())?;
        out.number(directory.own)?;
        out.number(directory.small.bytes)?;
        out.number(directory.small.files)?;
        out.number(match directory.state {
            State::Read => 0,
            State::Unreadable => 1,
            State::Mount => 2,
            State::Cloud => 3,
        })?;
    }
    out.count(tree.files.len())?;
    for file in &tree.files {
        out.number(file.directory.into())?;
        out.bytes(&file.name)?;
        out.after(&mut inode, file.inode)?;
        out.0.write_all(&file.birth.0.to_le_bytes())?;
        out.number(file.bytes)?;
        out.number(file.has_more_names.into())?;
    }
    out.count(tree.links.len())?;
    for link in &tree.links {
        out.number(link.directory.into())?;
        out.after(&mut inode, link.inode)?;
        out.number(link.bytes)?;
    }
    out.0.finish()
}

pub(crate) fn read_header(file: impl Read) -> Result<Header, Unusable> {
    header(&mut open(file)?)
}

pub(crate) fn read(file: impl Read) -> Result<(Header, Tree), Unusable> {
    let mut from = open(file)?;
    let header = header(&mut from)?;
    let mut tree = Tree::default();
    let mut inode = 0;
    let directories = from.index()?;
    for index in 0..directories {
        let parent = index
            .checked_sub(from.index()?)
            .filter(|&parent| parent < index || index == ROOT)
            .ok_or(Unusable::Damaged)?;
        tree.directories.push(Directory {
            parent,
            name: from.bytes()?.into(),
            inode: from.after(&mut inode)?,
            birth: from.birth()?,
            own: from.number()?,
            small: Sum {
                bytes: from.number()?,
                files: from.number()?,
            },
            state: match from.number()? {
                0 => State::Read,
                1 => State::Unreadable,
                2 => State::Mount,
                3 => State::Cloud,
                _ => return Err(Unusable::Damaged),
            },
        });
    }
    let known = |index: Index| {
        Some(index)
            .filter(|&index| index < directories)
            .ok_or(Unusable::Damaged)
    };
    for _ in 0..from.index()? {
        tree.files.push(File {
            directory: known(from.index()?)?,
            name: from.bytes()?.into(),
            inode: from.after(&mut inode)?,
            birth: from.birth()?,
            bytes: from.number()?,
            has_more_names: from.number()? != 0,
        });
    }
    for _ in 0..from.index()? {
        tree.links.push(Link {
            directory: known(from.index()?)?,
            inode: from.after(&mut inode)?,
            bytes: from.number()?,
        });
    }
    // Reading to the end is what checks the sum.
    if directories == 0 || from.0.read(&mut [0])? != 0 {
        return Err(Unusable::Damaged);
    }
    Ok((header, tree))
}

type Stream<R> = Reader<BufReader<io::Take<GzDecoder<BufReader<R>>>>>;

fn open<R: Read>(file: R) -> Result<Stream<R>, Unusable> {
    let mut file = BufReader::new(file);
    let mut line = Vec::new();
    file.by_ref().take(64).read_until(b'\n', &mut line)?;
    let version = line
        .strip_prefix(START)
        .and_then(|rest| rest.strip_suffix(b"\n"));
    match version {
        Some(version) if version == VERSION.as_bytes() => {}
        Some(version) if version.iter().all(u8::is_ascii_digit) && !version.is_empty() => {
            return Err(Unusable::Newer);
        }
        _ => return Err(Unusable::Damaged),
    }
    Ok(Reader(BufReader::new(
        GzDecoder::new(file).take(MOST_BYTES),
    )))
}

/// Reads the header, which has a sum of its own, because the one of the whole
/// file is only known at its end.
fn header<R: Read>(from: &mut Reader<R>) -> Result<Header, Unusable> {
    let start = from.bytes()?;
    let mut sum = [0; 4];
    from.0.read_exact(&mut sum)?;
    if u32::from_le_bytes(sum) != checksum(&start) {
        return Err(Unusable::Damaged);
    }
    let from = &mut Reader(&start[..]);
    Ok(Header {
        path: from.bytes()?,
        at: from.signed()?,
        disk: from.bytes()?,
        space: Space {
            size: from.number()?,
            free: from.number()?,
            used: from.number()?,
        },
        inode: from.number()?,
        birth: Birth(from.index()?),
        files: from.number()?,
        deleted: from.number()?.checked_sub(1),
    })
}

struct Writer<W>(W);

impl<W: Write> Writer<W> {
    fn number(&mut self, mut number: u64) -> io::Result<()> {
        loop {
            let [low, ..] = number.to_le_bytes();
            number >>= 7;
            if number == 0 {
                return self.0.write_all(&[low & 0x7f]);
            }
            self.0.write_all(&[low | 0x80])?;
        }
    }

    fn count(&mut self, count: usize) -> io::Result<()> {
        self.number(count as u64)
    }

    /// Small numbers of either sign take few bytes.
    fn signed(&mut self, number: i64) -> io::Result<()> {
        self.number(((number << 1) ^ (number >> 63)).cast_unsigned())
    }

    /// Writes the difference with the last one, because neighbours are close.
    fn after(&mut self, last: &mut u64, number: u64) -> io::Result<()> {
        let difference = number.wrapping_sub(*last).cast_signed();
        *last = number;
        self.signed(difference)
    }

    fn bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.count(bytes.len())?;
        self.0.write_all(bytes)
    }
}

struct Reader<R>(R);

impl<R: Read> Reader<R> {
    fn number(&mut self) -> Result<u64, Unusable> {
        let mut number = 0;
        for shift in (0..64).step_by(7) {
            let mut byte = [0];
            self.0.read_exact(&mut byte)?;
            let part = u64::from(byte[0] & 0x7f);
            if shift == 63 && part > 1 {
                return Err(Unusable::Damaged);
            }
            number |= part << shift;
            if byte[0] & 0x80 == 0 {
                return Ok(number);
            }
        }
        Err(Unusable::Damaged)
    }

    fn index(&mut self) -> Result<Index, Unusable> {
        Index::try_from(self.number()?).map_err(|_| Unusable::Damaged)
    }

    fn signed(&mut self) -> Result<i64, Unusable> {
        let number = self.number()?;
        Ok((number >> 1).cast_signed() ^ -(number & 1).cast_signed())
    }

    fn after(&mut self, last: &mut u64) -> Result<u64, Unusable> {
        *last = last.wrapping_add(self.signed()?.cast_unsigned());
        Ok(*last)
    }

    fn birth(&mut self) -> Result<Birth, Unusable> {
        let mut bytes = [0; 4];
        self.0.read_exact(&mut bytes)?;
        Ok(Birth(u32::from_le_bytes(bytes)))
    }

    fn bytes(&mut self) -> Result<Vec<u8>, Unusable> {
        let length = self.number()?;
        if length > LONGEST {
            return Err(Unusable::Damaged);
        }
        let mut bytes = Vec::new();
        self.0.by_ref().take(length).read_to_end(&mut bytes)?;
        if bytes.len() as u64 == length {
            Ok(bytes)
        } else {
            Err(Unusable::Damaged)
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn header() -> Header {
        Header {
            path: b"/srv/a\xff".to_vec(),
            at: -5,
            disk: b"id".to_vec(),
            space: Space {
                size: 10,
                free: 3,
                used: u64::MAX,
            },
            inode: 2,
            birth: Birth(7),
            files: 6,
            deleted: Some(1),
        }
    }

    fn directory(parent: Index, name: &[u8], inode: u64, state: State) -> Directory {
        Directory {
            parent,
            name: name.into(),
            inode,
            birth: Birth(9),
            own: 4096,
            small: Sum { bytes: 1, files: 2 },
            state,
        }
    }

    fn tree() -> Tree {
        Tree {
            directories: vec![
                directory(ROOT, b"", 2, State::Read),
                directory(ROOT, b"a", u64::MAX, State::Unreadable),
                directory(1, b"b", 0, State::Mount),
                directory(ROOT, b"c", 5, State::Cloud),
            ],
            files: vec![File {
                directory: 2,
                name: (*b"large").into(),
                inode: 11,
                birth: Birth(0),
                bytes: 1 << 40,
                has_more_names: true,
            }],
            links: vec![Link {
                directory: 3,
                inode: 12,
                bytes: 512,
            }],
        }
    }

    #[test]
    fn reads_what_it_wrote() {
        let file = write(&header(), &tree()).unwrap();
        assert_eq!(read_header(&file[..]).unwrap(), header());
        assert_eq!(read(&file[..]).unwrap(), (header(), tree()));
    }

    /// The header and tree above, as each version wrote them.
    const FILES: &[&[u8]] = &[include_bytes!("../tests/formats/1.snapshot")];

    #[test]
    fn reads_the_files_of_every_version() {
        for &file in FILES {
            assert_eq!(read(file).unwrap(), (header(), tree()));
        }
    }

    #[test]
    #[ignore = "writes the file for a new version"]
    fn write_the_file_of_this_version() {
        let path = format!("tests/formats/{VERSION}.snapshot");
        std::fs::write(path, write(&header(), &tree()).unwrap()).unwrap();
    }

    #[test]
    fn a_changed_byte_never_gives_another_header() {
        let file = write(&header(), &tree()).unwrap();
        for place in 0..file.len() {
            for change in 1..=u8::MAX {
                let mut file = file.clone();
                file[place] ^= change;
                if let Ok(answer) = read_header(&file[..]) {
                    assert_eq!(answer, header(), "{place} {change}");
                }
            }
        }
    }

    #[test]
    fn a_newer_version_is_not_called_damaged() {
        assert!(matches!(
            read(&b"diskgrew snapshot 2\nanything"[..]),
            Err(Unusable::Newer)
        ));
        for file in [
            &b""[..],
            b"diskgrew snapshot \n",
            b"diskgrew snapshot x\n",
            b"other\n",
            b"diskgrew snapshot 1\n",
        ] {
            assert!(matches!(read(file), Err(Unusable::Damaged)));
        }
    }

    #[test]
    fn refuses_a_tree_that_is_none() {
        for change in [
            |tree: &mut Tree| tree.directories.clear(),
            |tree: &mut Tree| tree.files[0].directory = 4,
            |tree: &mut Tree| tree.links[0].directory = 4,
            |tree: &mut Tree| tree.directories[2].parent = 2,
        ] {
            let mut tree = tree();
            change(&mut tree);
            let file = write(&header(), &tree).unwrap();
            assert!(matches!(read(&file[..]), Err(Unusable::Damaged)));
        }
    }

    proptest! {
        #[test]
        fn numbers_survive(number: u64, signed: i64, last: u64) {
            let mut out = Writer(Vec::new());
            out.number(number).unwrap();
            out.signed(signed).unwrap();
            out.after(&mut last.clone(), number).unwrap();
            let mut from = Reader(&out.0[..]);
            prop_assert_eq!(from.number().unwrap(), number);
            prop_assert_eq!(from.signed().unwrap(), signed);
            prop_assert_eq!(from.after(&mut last.clone()).unwrap(), number);
        }

        #[test]
        fn a_changed_byte_never_gives_another_answer(
            place: prop::sample::Index,
            change in 1..=u8::MAX,
        ) {
            let mut file = write(&header(), &tree()).unwrap();
            let place = place.index(file.len());
            file[place] ^= change;
            if let Ok(answer) = read(&file[..]) {
                prop_assert_eq!(answer, (header(), tree()));
            }
        }

        #[test]
        fn a_file_that_ends_early_is_noticed(length: prop::sample::Index) {
            let file = write(&header(), &tree()).unwrap();
            prop_assert!(read(&file[..length.index(file.len())]).is_err());
        }

        #[test]
        fn any_content_is_read_or_refused(content: Vec<u8>) {
            let mut file = [START, VERSION.as_bytes(), b"\n"].concat();
            let mut out = GzEncoder::new(&mut file, Compression::fast());
            out.write_all(&content).unwrap();
            out.finish().unwrap();
            let _ = read(&file[..]);
        }
    }
}
