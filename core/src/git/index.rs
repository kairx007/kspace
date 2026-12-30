//! The format of git's index, described in git's own documentation as
//! "gitformat-index".

/// How much space all names together may take. Version 4 shortens names, so a
/// small file made to do harm could otherwise fill the memory.
const NAMES_LIMIT: usize = 512 << 20;

/// The lengths of SHA-1 and SHA-256.
const HASHES: [usize; 2] = [20, 32];

/// Stands for a name that isn't plain ASCII. No file name contains it.
const UNCLEAR: u8 = b'/';

/// The files that one repo tracks.
#[derive(Debug, PartialEq)]
pub(super) struct Index {
    /// Comparable paths, sorted.
    files: Vec<Box<[u8]>>,
    /// Folders listed without what is inside, sorted.
    folders: Vec<Box<[u8]>>,
}

impl Index {
    /// `None` if there is anything in it that isn't understood.
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        // Only the repo's settings say which hash it uses. But the entries
        // have to fit together, which they can't with the wrong length.
        let mut fitting = HASHES.iter().filter_map(|&hash| parse(bytes, hash));
        let index = fitting.next()?;
        fitting.all(|other| other == index).then_some(index)
    }

    /// Whether `path`, relative to the repo, is, holds, or may hold a tracked
    /// file.
    pub(super) fn may_hold(&self, path: &[u8]) -> bool {
        let path = comparable(path);
        let holds = |list: &[Box<[u8]>]| {
            // The names after a path include those inside it, though others,
            // such as `path-b/file`, can come between.
            let inside = [&path, &b"\0"[..]].concat();
            let next = list.partition_point(|file| **file < *inside);
            list.get(next).is_some_and(|file| file.starts_with(&inside))
                || list.binary_search_by(|file| (**file).cmp(&path)).is_ok()
        };
        let mut around = path
            .iter()
            .enumerate()
            .filter(|&(_, &byte)| byte == 0)
            .map(|(end, _)| &path[..end]);
        holds(&self.files)
            || holds(&self.folders)
            || around.any(|folder| {
                self.folders
                    .binary_search_by(|known| (**known).cmp(folder))
                    .is_ok()
            })
    }
}

/// A path in a form that is the same for any two that could be the same file.
///
/// Whether letter case and the ways to write an accent make a difference
/// depends on the disk, so they never do here. Names with other than ASCII
/// letters all count as the same, which errs on the careful side.
fn comparable(path: &[u8]) -> Box<[u8]> {
    let mut result = Vec::with_capacity(path.len());
    for (number, name) in path.split(|&byte| byte == b'/').enumerate() {
        if number > 0 {
            result.push(0);
        }
        let start = result.len();
        if name.is_ascii() {
            result.extend(name.iter().map(u8::to_ascii_lowercase));
        } else if !push_as_ascii(name, &mut result) {
            result.truncate(start);
            result.push(UNCLEAR);
        }
    }
    result.into()
}

/// Appends a name in which only letters stand out that macOS treats as the
/// same as an ASCII one. False if there are others.
fn push_as_ascii(name: &[u8], result: &mut Vec<u8>) -> bool {
    let Ok(name) = std::str::from_utf8(name) else {
        return false;
    };
    for letter in name.chars() {
        let plain = match letter {
            'ſ' => "s",
            '\u{212a}' => "k",
            'ß' | 'ẞ' => "ss",
            'ﬀ' => "ff",
            'ﬁ' => "fi",
            'ﬂ' => "fl",
            'ﬃ' => "ffi",
            'ﬄ' => "ffl",
            'ﬅ' | 'ﬆ' => "st",
            '\u{37e}' => ";",
            '\u{1fef}' => "`",
            letter if letter.is_ascii() => {
                result.push(letter.to_ascii_lowercase() as u8);
                continue;
            }
            _ => return false,
        };
        result.extend(plain.bytes());
    }
    true
}

/// Reads from the start of what is left.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn number(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn short(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn until_zero(&mut self) -> Option<&'a [u8]> {
        let length = self.0.iter().position(|&byte| byte == 0)?;
        let text = self.take(length)?;
        self.take(1)?;
        Some(text)
    }

    /// A number of any length, as version 4 stores them.
    fn packed(&mut self) -> Option<usize> {
        let mut value = 0_usize;
        loop {
            let byte = self.take(1)?[0];
            value = value.checked_add(usize::from(byte & 0x7f))?;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            value = value.checked_add(1)?.checked_mul(0x80)?;
        }
    }
}

fn parse(bytes: &[u8], hash: usize) -> Option<Index> {
    // The hash at the end covers the whole file.
    let mut reader = Reader(bytes.get(..bytes.len().checked_sub(hash)?)?);
    if reader.take(4)? != b"DIRC" {
        return None;
    }
    let version = reader.number()?;
    if !(2..=4).contains(&version) {
        return None;
    }
    let mut index = Index {
        files: Vec::new(),
        folders: Vec::new(),
    };
    let mut names = 0;
    let mut name = Vec::new();
    for _ in 0..reader.number()? {
        let before = reader.0.len();
        // Times and numbers of the file when it was last looked at.
        reader.take(24)?;
        let mode = reader.number()?;
        // Owner, size and hash.
        reader.take(12 + hash)?;
        let flags = reader.short()?;
        let extended = flags & 0x4000 != 0;
        if extended {
            if version == 2 {
                return None;
            }
            reader.take(2)?;
        }
        let previous = std::mem::take(&mut name);
        if version == 4 {
            let kept = previous.len().checked_sub(reader.packed()?)?;
            name.extend(&previous[..kept]);
            name.extend(reader.until_zero()?);
        } else {
            name.extend(reader.until_zero()?);
            // Zeros up to a multiple of eight, the one just read included.
            let length = before - reader.0.len();
            let padding = reader.take(length.next_multiple_of(8) - length)?;
            if padding.iter().any(|&byte| byte != 0) {
                return None;
            }
        }
        names += name.len();
        let length = usize::from(flags & 0xfff);
        // A file with conflicts is listed several times.
        if name.len().min(0xfff) != length || name < previous || names > NAMES_LIMIT {
            return None;
        }
        let (path, list) = match mode & 0o170_000 {
            0o040_000 => (name.strip_suffix(b"/")?, &mut index.folders),
            // A file, a link, or a repo inside this one.
            0o100_000 | 0o120_000 | 0o160_000 => (&name[..], &mut index.files),
            _ => return None,
        };
        if path.split(|&byte| byte == b'/').any(<[u8]>::is_empty) {
            return None;
        }
        list.push(comparable(path));
    }
    while !reader.0.is_empty() {
        let kind = reader.take(4)?;
        let length = reader.number()? as usize;
        reader.take(length)?;
        // Those in lowercase have to be understood. The one for folders listed
        // without their contents is; the one for an index split over several
        // files is not.
        if !kind[0].is_ascii_uppercase() && kind != b"sdir" {
            return None;
        }
    }
    index.files.sort_unstable();
    index.folders.sort_unstable();
    Some(index)
}
