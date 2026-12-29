//! The files in a cart or runtime, an EROFS image, from its directories: nothing is mounted or unpacked, and
//! it works on every system.
//! The format: https://docs.kernel.org/filesystems/erofs.html

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::archives;
use crate::media::image_size;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// With the number of files in it and its directories
    Directory(usize),
    File,
    /// With its target
    Link(String),
    /// Devices, pipes and sockets
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// From the image's root, without a slash in front
    pub path: String,
    /// Unpacked. A directory's is that of all in it
    pub size: u64,
    pub kind: Kind,
}

impl Entry {
    pub fn is_directory(&self) -> bool {
        matches!(self.kind, Kind::Directory(_))
    }

    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or_default()
    }

    /// How many directories it's in
    pub fn depth(&self) -> usize {
        self.path.matches('/').count()
    }
}

/// The number of files and their size
pub fn total(entries: &[Entry]) -> (usize, u64) {
    let files = entries.iter().filter(|e| !e.is_directory());
    files.fold((0, 0), |(n, size), e| (n + 1, size + e.size))
}

pub fn size_text(bytes: u64) -> String {
    match bytes {
        1 => "1 byte".into(),
        0..1000 => format!("{bytes} bytes"),
        _ => crate::media::size_text(bytes),
    }
}

/// The entries to show, by index: those in open directories, or the files with `search` (in lower case) in their path
pub fn shown(entries: &[Entry], open: &HashSet<String>, search: &str) -> Vec<usize> {
    if !search.is_empty() {
        return (0..entries.len()).filter(|i| !entries[*i].is_directory() && entries[*i].path.to_lowercase().contains(search)).collect();
    }
    let mut out = Vec::new();
    // what's in this one is hidden
    let mut closed: Option<&str> = None;
    for (i, e) in entries.iter().enumerate() {
        if closed.is_some_and(|c| e.path.strip_prefix(c).is_some_and(|rest| rest.starts_with('/'))) {
            continue;
        }
        closed = (e.is_directory() && !open.contains(&e.path)).then_some(&e.path);
        out.push(i);
    }
    out
}

/// What's in a cart or runtime, or in an installer or archive to make them from
pub fn list(file: &Path) -> Result<Vec<Entry>, String> {
    if archives::can_list(file) { archives::read(file) } else { read(file) }
}

/// Entries in the order `read` gives them, from paths with their size, in any order and without all directories.
/// The last of several with the same path counts, as when unpacking
pub fn tree(files: Vec<(String, u64, Kind)>) -> Vec<Entry> {
    #[derive(Default)]
    struct Node {
        /// None for a directory
        file: Option<(u64, Kind)>,
        inside: HashMap<String, Node>,
    }
    fn add(node: Node, path: &str, out: &mut Vec<Entry>) -> (usize, u64) {
        let mut found: Vec<(String, Node)> = node.inside.into_iter().collect();
        found.sort_by_cached_key(|(name, n)| (Reverse(n.file.is_none()), name.to_lowercase(), name.clone()));
        let (mut files, mut size) = (0, 0);
        for (name, mut node) in found {
            let path = format!("{path}{name}");
            let (n, own) = if let Some((own, kind)) = node.file.take() {
                out.push(Entry { path, size: own, kind });
                (1, own)
            } else {
                let place = out.len();
                out.push(Entry { path: path.clone(), size: 0, kind: Kind::Directory(0) });
                let (n, inside) = add(node, &format!("{path}/"), out);
                (out[place].kind, out[place].size) = (Kind::Directory(n), inside);
                (n, inside)
            };
            files += n;
            size += own;
        }
        (files, size)
    }
    /// No game has directories this deep
    const DEEPEST: usize = 100;
    let mut root = Node::default();
    for (path, size, kind) in files {
        let path = printable(path.as_bytes());
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        if parts.is_empty() || parts.len() > DEEPEST {
            continue;
        }
        let node = parts.iter().fold(&mut root, |node, part| {
            node.file = None;
            node.inside.entry(part.to_string()).or_default()
        });
        if !matches!(kind, Kind::Directory(_)) && node.inside.is_empty() {
            node.file = Some((size, kind));
        }
    }
    let mut out = Vec::new();
    add(root, "", &mut out);
    out
}

/// What's in an image, each directory followed by what's in it, directories first
pub fn read(image: &Path) -> Result<Vec<Entry>, String> {
    let failed = |e: String| format!("{}: {e}", image.display());
    let mut file = File::open(image).map_err(|e| failed(e.to_string()))?;
    if image_size(&mut file).map_err(|e| failed(e.to_string()))?.is_none() {
        return Err(failed("not a package or runtime".into()));
    }
    let mut out = Vec::new();
    let mut image = Image { file, block: 0, inodes: 0 };
    image.superblock().and_then(|root| image.directory(root, "", &mut HashSet::new(), &mut out)).map_err(failed)?;
    Ok(out)
}

const DAMAGED: &str = "its list of files is damaged";
/// Features up to this one don't change where directories are
const KNOWN_FEATURES: u32 = 0x7f;
/// No directory or link target is near this size
const LIMIT: u64 = 1 << 26;

struct Image {
    file: File,
    block: u64,
    /// Where the inodes are
    inodes: u64,
}

struct Inode {
    mode: u16,
    size: u64,
    /// Whether all of the data is at `start`, or its last block after the inode, at `tail`. None if it's compressed
    inline: Option<bool>,
    start: u64,
    tail: u64,
}

fn number(d: &[u8], at: usize, len: usize) -> u64 {
    d[at..at + len].iter().rev().fold(0, |n, b| n << 8 | *b as u64)
}

impl Image {
    fn at(&mut self, position: u64, len: u64) -> Result<Vec<u8>, String> {
        let mut data = vec![0; len as usize];
        self.file.seek(SeekFrom::Start(position)).and_then(|_| self.file.read_exact(&mut data))
            .map_err(|e| if e.kind() == std::io::ErrorKind::UnexpectedEof { "it's incomplete".into() } else { e.to_string() })?;
        Ok(data)
    }

    /// Returns the number of the root directory's inode
    fn superblock(&mut self) -> Result<u64, String> {
        let sb = self.at(1024, 128)?;
        if number(&sb, 80, 4) as u32 & !KNOWN_FEATURES != 0 || sb[90] != 0 {
            return Err("It was made with a newer version of EROFS than Kazeta Creator can read".into());
        }
        self.block = 1 << sb[12];
        self.inodes = number(&sb, 40, 4) * self.block;
        Ok(number(&sb, 14, 2))
    }

    fn inode(&mut self, nid: u64) -> Result<Inode, String> {
        let position = nid.checked_mul(32).and_then(|p| p.checked_add(self.inodes)).ok_or(DAMAGED)?;
        let d = self.at(position, 32)?;
        let format = number(&d, 0, 2);
        let (len, size) = if format & 1 == 0 { (32, number(&d, 8, 4)) } else { (64, number(&d, 8, 8)) };
        // extended attributes are between the inode and its data
        let attributes = match number(&d, 2, 2) {
            0 => 0,
            n => 12 + 4 * (n - 1),
        };
        let inline = match format >> 1 & 7 {
            0 => Some(false),
            2 => Some(true),
            _ => None,
        };
        Ok(Inode { mode: number(&d, 4, 2) as u16, size, inline, start: number(&d, 16, 4) * self.block, tail: position + len + attributes })
    }

    /// The data of a directory or link
    fn data(&mut self, inode: &Inode) -> Result<Vec<u8>, String> {
        let inline = inode.inline.filter(|_| inode.size <= LIMIT).ok_or(DAMAGED)?;
        if !inline {
            return self.at(inode.start, inode.size);
        }
        let blocks = inode.size / self.block * self.block;
        let mut data = if blocks > 0 { self.at(inode.start, blocks)? } else { Vec::new() };
        data.extend(self.at(inode.tail, inode.size - blocks)?);
        Ok(data)
    }

    /// Adds what's in a directory to `out`, returns the number of files and their size. `path` is empty or ends with a slash
    fn directory(&mut self, nid: u64, path: &str, above: &mut HashSet<u64>, out: &mut Vec<Entry>) -> Result<(usize, u64), String> {
        let inode = self.inode(nid)?;
        // (a directory in itself would never end)
        if inode.mode & 0o170000 != 0o040000 || !above.insert(nid) {
            return Err(DAMAGED.into());
        }
        let data = self.data(&inode)?;
        let mut found = Vec::new();
        for block in data.chunks(self.block as usize) {
            for (nid, name) in names(block).ok_or(DAMAGED)? {
                if name != "." && name != ".." {
                    let inode = self.inode(nid)?;
                    found.push((name, nid, inode));
                }
            }
        }
        found.sort_by_cached_key(|(name, _, inode)| (Reverse(inode.mode & 0o170000 == 0o040000), name.to_lowercase(), name.clone()));
        let (mut files, mut size) = (0, 0);
        for (name, nid, inode) in found {
            let path = format!("{path}{name}");
            let (kind, own) = match inode.mode & 0o170000 {
                0o040000 => {
                    let place = out.len();
                    out.push(Entry { path: path.clone(), size: 0, kind: Kind::Directory(0) });
                    let (n, inside) = self.directory(nid, &format!("{path}/"), above, out)?;
                    (out[place].kind, out[place].size) = (Kind::Directory(n), inside);
                    files += n;
                    size += inside;
                    continue;
                }
                0o100000 => (Kind::File, inode.size),
                0o120000 => (Kind::Link(printable(&self.data(&inode)?)), 0),
                _ => (Kind::Other, 0),
            };
            files += 1;
            size += own;
            out.push(Entry { path, size: own, kind });
        }
        above.remove(&nid);
        Ok((files, size))
    }
}

/// The inode numbers and names in a block of a directory: the entries, then the names
fn names(block: &[u8]) -> Option<Vec<(u64, String)>> {
    const ENTRY: usize = 12;
    let start = |i: usize| block.get(i * ENTRY..(i + 1) * ENTRY).map(|e| number(e, 8, 2) as usize);
    let first = start(0)?;
    if first == 0 || first % ENTRY != 0 {
        return None;
    }
    let count = first / ENTRY;
    (0..count).map(|i| {
        let end = if i + 1 < count { start(i + 1)? } else { block.len() };
        // the last one can be followed by zeros up to the end of the block
        let name = block.get(start(i)?..end)?.split(|b| *b == 0).next()?;
        let name = printable(name);
        (!name.is_empty() && !name.contains('/')).then(|| (number(block, i * ENTRY, 8), name))
    }).collect()
}

/// Names can have any characters, also those that control a terminal
fn printable(name: &[u8]) -> String {
    String::from_utf8_lossy(name).chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn lists_an_image() {
        let dir = dir("contents");
        let cart = dir.join("cart");
        fs::create_dir_all(cart.join("Data/empty")).unwrap();
        fs::write(cart.join("game.exe"), vec![7; 10_000]).unwrap();
        fs::write(cart.join("Data/é.txt"), "hello").unwrap();
        // a directory of several blocks
        fs::create_dir(cart.join("many")).unwrap();
        for i in 0..700 {
            fs::write(cart.join(format!("many/a file with a rather long name {i:03}")), "x").unwrap();
        }
        std::os::unix::fs::symlink("Data/é.txt", cart.join("link")).unwrap();
        let image = dir.join("cart.kzp");
        let made = Command::new("mkfs.erofs").args(["-zlz4", "-x", "-1"]).arg(&image).arg(&cart).stdout(Stdio::null()).stderr(Stdio::null()).status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("skipped: no mkfs.erofs");
            return;
        }
        let entries = read(&image).unwrap();
        let of = |path: &str| entries.iter().find(|e| e.path == path).unwrap();
        assert_eq!(entries.iter().filter(|e| e.depth() == 0).map(|e| e.name()).collect::<Vec<_>>(), ["Data", "many", "game.exe", "link"]);
        assert_eq!((&of("Data").kind, of("Data").size), (&Kind::Directory(1), 5));
        assert_eq!(of("Data/empty").kind, Kind::Directory(0));
        assert_eq!((&of("Data/é.txt").kind, of("Data/é.txt").size), (&Kind::File, 5));
        assert_eq!((&of("many").kind, of("many").size), (&Kind::Directory(700), 700));
        assert_eq!(of("many/a file with a rather long name 699").size, 1);
        assert_eq!(of("link").kind, Kind::Link("Data/é.txt".into()));
        assert_eq!(total(&entries), (703, 10_705));

        let paths = |open: &[&str], search: &str| -> Vec<&str> {
            shown(&entries, &open.iter().map(|o| o.to_string()).collect(), search).into_iter().map(|i| entries[i].path.as_str()).collect()
        };
        assert_eq!(paths(&[], ""), ["Data", "many", "game.exe", "link"]);
        assert_eq!(paths(&["Data"], ""), ["Data", "Data/empty", "Data/é.txt", "many", "game.exe", "link"]);
        // (open, but in one that isn't)
        assert_eq!(paths(&["Data/empty"], "").len(), 4);
        assert_eq!(paths(&[], "data/"), ["Data/é.txt"]);

        // a damaged one doesn't crash or hang it, whatever is wrong with it
        fs::remove_dir_all(cart.join("many")).unwrap();
        assert!(Command::new("mkfs.erofs").args(["-zlz4", "-x", "-1"]).arg(&image).arg(&cart).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success());
        let good = fs::read(&image).unwrap();
        let file = fs::OpenOptions::new().write(true).open(&image).unwrap();
        for at in 1024..good.len().min(8192) {
            for bad in [good[at] ^ 0xff, good[at] ^ 1] {
                std::os::unix::fs::FileExt::write_all_at(&file, &[bad], at as u64).unwrap();
                let _ = read(&image);
            }
            std::os::unix::fs::FileExt::write_all_at(&file, &good[at..at + 1], at as u64).unwrap();
        }
        assert_eq!(read(&image).unwrap().len(), 5);
        file.set_len(1500).unwrap();
        assert!(read(&image).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_other_files() {
        let dir = dir("contents-other");
        fs::write(dir.join("a.kzp"), "not a cart").unwrap();
        assert!(read(&dir.join("a.kzp")).unwrap_err().ends_with("not a package or runtime"));
        assert!(read(&dir.join("b.kzp")).is_err());
        // no entries, names outside of the block, a slash in a name
        assert_eq!(names(&[]), None);
        assert_eq!(names(&[0; 12]), None);
        let entry = |name: u16, text: &[u8]| [&[5, 0, 0, 0, 0, 0, 0, 0][..], &name.to_le_bytes(), &[1, 0], text].concat();
        assert_eq!(names(&entry(12, b"ab\0\0")), Some(vec![(5, "ab".into())]));
        assert_eq!(names(&entry(24, b"ab")), None);
        assert_eq!(names(&entry(12, b"../x")), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
