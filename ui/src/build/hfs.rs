//! Classic Mac (HFS) disc images, which 7z can't read (it only knows HFS+). Each file's data fork is
//! written under its name, a non-empty resource fork next to it as `<name>.rsrc`, the raw fork that
//! ScummVM's MacResManager reads. The image can start with an Apple partition map (CDs) or with the
//! volume itself (floppies). '/' in Mac names becomes ':', as macOS shows it.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

type Extents = Vec<(u16, u16)>;
/// A key and what's stored under it
type Record = (Vec<u8>, Vec<u8>);

fn slice(data: &[u8], at: usize, len: usize) -> Result<&[u8], String> {
    data.get(at..at + len).ok_or_else(|| "the HFS image is damaged".into())
}

fn u16_at(data: &[u8], at: usize) -> Result<u16, String> {
    Ok(u16::from_be_bytes(slice(data, at, 2)?.try_into().unwrap_or_default()))
}

fn u32_at(data: &[u8], at: usize) -> Result<u32, String> {
    Ok(u32::from_be_bytes(slice(data, at, 4)?.try_into().unwrap_or_default()))
}

fn extents(rec: &[u8], at: usize) -> Result<Extents, String> {
    (0..3).map(|i| Ok((u16_at(rec, at + i * 4)?, u16_at(rec, at + i * 4 + 2)?))).collect()
}

struct Volume<'a> {
    image: &'a [u8],
    block_size: usize,
    first_block: usize,
    /// The extents of fragmented files beyond the first three, by fork, file and first block
    overflow: HashMap<(u8, u32, u16), Extents>,
}

impl Volume<'_> {
    /// `file`: its id and fork, None for the volume's own files
    fn fork(&self, mut extents: Extents, length: usize, file: Option<(u32, u8)>) -> Result<Vec<u8>, String> {
        let mut data = Vec::new();
        let mut i = 0;
        while data.len() < length {
            if i == extents.len() {
                let start: u16 = extents.iter().fold(0, |n, e| n.wrapping_add(e.1));
                let more = file.and_then(|(id, fork)| self.overflow.get(&(fork, id, start))).ok_or("missing extents in the HFS image")?;
                extents.extend(more);
            }
            let (start, count) = extents[i];
            i += 1;
            let offset = self.first_block + start as usize * self.block_size;
            let end = (offset + count as usize * self.block_size).min(self.image.len());
            data.extend(self.image.get(offset..end).ok_or("the HFS image is damaged")?);
        }
        data.truncate(length);
        Ok(data)
    }

    /// The (key, record) pairs of a B-tree's leaves
    fn leaves(&self, extents: Extents, length: usize) -> Result<Vec<Record>, String> {
        let tree = self.fork(extents, length, None)?;
        let mut out = Vec::new();
        if tree.is_empty() {
            return Ok(out);
        }
        let node_size = u16_at(&tree, 32)? as usize;
        let mut node = u32_at(&tree, 24)? as usize; // first leaf
        while node != 0 {
            let n = slice(&tree, node * node_size, node_size)?;
            for r in 0..u16_at(n, 10)? as usize {
                let start = u16_at(n, node_size.checked_sub(2 * (r + 1)).ok_or("the HFS image is damaged")?)? as usize;
                let len = slice(n, start, 1)?[0] as usize;
                let data = start + 1 + len;
                let record = data + data % 2; // records start at an even offset
                out.push((slice(n, start + 1, len)?.to_vec(), n.get(record..).unwrap_or_default().to_vec()));
            }
            node = u32_at(n, 0)? as usize;
        }
        Ok(out)
    }
}

pub fn extract(path: &Path, out_dir: &Path) -> Result<(), String> {
    let image = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut base = 0;
    if image.get(512..514) == Some(b"PM") {
        for i in 1..=u32_at(&image, 516)? as usize {
            let entry = slice(&image, i * 512, 512)?;
            if entry[48..80].split(|b| *b == 0).next() == Some(b"Apple_HFS") {
                base = u32_at(entry, 8)? as usize * 512;
                break;
            }
        }
    }
    let mdb = image.get(base + 1024..base + 1024 + 162).filter(|m| m.starts_with(b"BD"))
        .ok_or_else(|| format!("{} is not an HFS image", path.file_name().unwrap_or_default().to_string_lossy()))?;
    let mut volume = Volume {
        image: &image,
        block_size: u32_at(mdb, 20)? as usize,
        first_block: base + u16_at(mdb, 28)? as usize * 512,
        overflow: HashMap::new(),
    };
    for (key, rec) in volume.leaves(extents(mdb, 134)?, u32_at(mdb, 130)? as usize)? {
        volume.overflow.insert((slice(&key, 0, 1)?[0], u32_at(&key, 1)?, u16_at(&key, 5)?), extents(&rec, 0)?);
    }

    let mut dirs: HashMap<u32, (u32, String)> = HashMap::new();
    let mut files = Vec::new();
    for (key, rec) in volume.leaves(extents(mdb, 150)?, u32_at(mdb, 146)? as usize)? {
        let parent = u32_at(&key, 1)?;
        let name = slice(&key, 6, slice(&key, 5, 1)?[0] as usize)?;
        let name = encoding_rs::MACINTOSH.decode_without_bom_handling(name).0.replace('/', ":");
        match rec.first() {
            Some(1) => { dirs.insert(u32_at(&rec, 6)?, (parent, name)); }
            Some(2) => files.push((parent, name, rec)),
            _ => {}
        }
    }
    let dir_path = |mut id: u32| -> Result<PathBuf, String> {
        let mut names = Vec::new();
        while id != 2 { // the root folder, named after the volume
            let (parent, name) = dirs.get(&id).filter(|_| names.len() < 1000).ok_or("the HFS image is damaged")?;
            if name == ".." || name == "." {
                return Err(format!("the HFS image has a folder named {name}"));
            }
            names.push(name);
            id = *parent;
        }
        Ok(names.iter().rev().fold(out_dir.to_path_buf(), |p, n| p.join(n)))
    };
    let fail = |e: std::io::Error| format!("can't unpack the HFS image: {e}");
    for id in dirs.keys() {
        fs::create_dir_all(dir_path(*id)?).map_err(fail)?;
    }
    for (parent, name, rec) in &files {
        let id = u32_at(rec, 20)?;
        let target = dir_path(*parent)?.join(name);
        fs::write(&target, volume.fork(extents(rec, 74)?, u32_at(rec, 26)? as usize, Some((id, 0)))?).map_err(fail)?;
        let length = u32_at(rec, 36)? as usize;
        if length > 0 {
            let mut name = target.into_os_string();
            name.push(".rsrc");
            fs::write(name, volume.fork(extents(rec, 86)?, length, Some((id, 0xff)))?).map_err(fail)?;
        }
    }
    Ok(())
}
