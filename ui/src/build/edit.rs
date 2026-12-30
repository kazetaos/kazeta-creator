//! Changes to files of the cart: INI settings and byte patches.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::recipes::Pairs;

/// What Python's str.strip removes
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// An existing key's first line in the section gets the value, a missing key is added at the end of its
/// section, a missing section at the end of the file. Line endings stay as the file has them
pub fn set_ini(path: &Path, settings: &Pairs<Pairs<String>>) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("ini: {}: {e}", path.display());
    let data = fs::read(path).map_err(fail)?;
    if data.starts_with(b"\xff\xfe") || data.starts_with(b"\xfe\xff") {
        return Err(format!("ini: {} is UTF-16, which isn't supported", path.display()));
    }
    let text = set_ini_text(&data.iter().map(|b| *b as char).collect::<String>(), settings); // bytes as they are
    let data: Option<Vec<u8>> = text.chars().map(|c| u8::try_from(c as u32).ok()).collect();
    fs::write(path, data.ok_or_else(|| format!("ini: {}: a setting has characters that aren't Latin-1", path.display()))?).map_err(fail)
}

pub fn set_ini_text(text: &str, settings: &Pairs<Pairs<String>>) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.split(newline).map(str::to_string).collect();
    for (section, values) in settings.iter() {
        for (key, value) in values.iter() {
            let header = format!("[{section}]").to_lowercase();
            let start = lines.iter().position(|l| strip(l).to_lowercase() == header).unwrap_or_else(|| {
                let trailing = lines.last().is_some_and(|l| l.is_empty()); // the file ends with a newline
                if trailing {
                    lines.pop();
                }
                lines.push(format!("[{section}]"));
                let start = lines.len() - 1;
                if trailing {
                    lines.push(String::new());
                }
                start
            });
            let end = (start + 1..lines.len()).find(|i| lines[*i].trim_start_matches(is_space).starts_with('[')).unwrap_or(lines.len());
            let name = |l: &str| l.split_once('=').map(|(k, _)| k.to_string());
            let found = (start + 1..end).find_map(|i| name(&lines[i]).filter(|k| strip(k).to_lowercase() == key.to_lowercase()).map(|k| (i, k)));
            if let Some((i, name)) = found {
                lines[i] = format!("{name}={value}");
            } else {
                let last = (start..end).rfind(|i| !strip(&lines[*i]).is_empty()).unwrap_or(start);
                lines.insert(last + 1, format!("{key}={value}"));
            }
        }
    }
    lines.join(newline)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Patch {
    offset: u64,
    original: Vec<u8>,
    new: Vec<u8>,
}

/// "offset original-bytes new-bytes", the bytes in hex
fn parse(text: &str) -> Option<Patch> {
    let fields: Vec<&str> = text.split_whitespace().collect();
    let [offset, original, new] = fields[..] else { return None };
    let offset = match offset.to_lowercase().strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => offset.parse(),
    }.ok()?;
    let bytes = |t: &str| -> Option<Vec<u8>> {
        (t.is_ascii() && t.len().is_multiple_of(2)).then(|| (0..t.len()).step_by(2).map(|i| u8::from_str_radix(&t[i..i + 2], 16).ok()).collect())?
    };
    let (original, new) = (bytes(original)?, bytes(new)?);
    (original.len() == new.len()).then_some(Patch { offset, original, new })
}

/// Applies patches after checking the original bytes, so a different version of the file stops the
/// build. In a UnityFS bundle (Unity's .unity3d/.bundle files) the offsets are into its uncompressed data
pub fn patch(path: &Path, name: &str, patches: &[String]) -> Result<(), String> {
    let fail = |e: String| format!("patches: {name}: {e}");
    let parsed: Vec<Patch> = patches.iter()
        .map(|p| parse(p).ok_or_else(|| fail(format!("'{p}' isn't 'offset original new' with bytes of the same length")))).collect::<Result<_, _>>()?;
    let io = |e: std::io::Error| fail(e.to_string());
    let mut file = File::options().read(true).write(true).open(path).map_err(io)?;
    let mut start = Vec::new();
    (&mut file).take(8).read_to_end(&mut start).map_err(io)?;
    if start == b"UnityFS\0" {
        let data = patch_unityfs(&fs::read(path).map_err(io)?, parsed).map_err(fail)?;
        return fs::write(path, data).map_err(io);
    }
    for p in parsed {
        let mut there = Vec::new();
        file.seek(SeekFrom::Start(p.offset)).map_err(io)?;
        (&mut file).take(p.original.len() as u64).read_to_end(&mut there).map_err(io)?;
        if there != p.original {
            return Err(fail(format!("unexpected bytes at {:#x}", p.offset)));
        }
        file.seek(SeekFrom::Start(p.offset)).and_then(|_| file.write_all(&p.new)).map_err(io)?;
    }
    Ok(())
}

/// Decompresses an LZ4 block (no frame) of `size` bytes
fn lz4_block(src: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut dst: Vec<u8> = Vec::with_capacity(size);
    let mut i = 0;
    let long = |i: &mut usize, mut n: usize| {
        if n == 15 {
            loop {
                let b = *src.get(*i)?;
                *i += 1;
                n += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        Some(n)
    };
    while i < src.len() {
        let token = src[i];
        i += 1;
        let n = long(&mut i, (token >> 4) as usize)?;
        dst.extend(src.get(i..i + n)?);
        i += n;
        if i >= src.len() {
            break;
        }
        let offset = u16::from_le_bytes([src[i], *src.get(i + 1)?]) as usize;
        i += 2;
        let n = long(&mut i, (token & 15) as usize)? + 4;
        let start = dst.len().checked_sub(offset).filter(|_| offset > 0)?;
        for k in start..start + n {
            dst.push(dst[k]);
        }
    }
    (dst.len() == size).then_some(dst)
}

/// Only the blocks holding a patch are unpacked, and they're stored uncompressed (unpacking the whole
/// bundle can make it many GB)
fn patch_unityfs(d: &[u8], mut patches: Vec<Patch>) -> Result<Vec<u8>, String> {
    let bad = || "the UnityFS bundle is damaged".to_string();
    let u32_at = |d: &[u8], at: usize| d.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])).ok_or_else(bad);
    let text_end = |at: usize| d.get(at..).and_then(|t| t.iter().position(|b| *b == 0)).map(|n| at + n + 1).ok_or_else(bad);
    let mut p = text_end(0)?;
    let format = u32_at(d, p)?;
    p = text_end(text_end(p + 4)?)?;
    let header = d[..p].to_vec(); // the signature, format, version and revision
    let (ci_size, ui_size, flags) = (u32_at(d, p + 8)? as usize, u32_at(d, p + 12)? as usize, u32_at(d, p + 16)?);
    p += 20;
    let align = |n: usize| if format >= 7 { n.next_multiple_of(16) } else { n };
    p = align(p);
    let (info, mut pos) = if flags & 0x80 != 0 { // blocks info at the end of the file
        (d.get(d.len().checked_sub(ci_size).ok_or_else(bad)?..), p)
    } else {
        (d.get(p..p + ci_size), p + ci_size)
    };
    // newer versions of Unity (from 2020.3 and 2021.2) start the blocks at a multiple of 16
    let padded = flags & 0x200 != 0;
    if padded {
        pos = pos.next_multiple_of(16);
    }
    let info = info.ok_or_else(bad)?;
    let info = match flags & 0x3f {
        0 => info.to_vec(),
        2 | 3 => lz4_block(info, ui_size).ok_or_else(bad)?,
        c => return Err(format!("unsupported compression of the blocks info ({c})")),
    };
    let count = u32_at(&info, 16)?;
    let mut q = 20;
    let mut start = 0u64;
    let mut blocks = Vec::new();
    let mut body: Vec<u8> = Vec::with_capacity(d.len());
    for _ in 0..count {
        let (size, mut packed) = (u32_at(&info, q)?, u32_at(&info, q + 4)?);
        let mut block_flags = info.get(q + 8..q + 10).map(|b| u16::from_be_bytes([b[0], b[1]])).ok_or_else(bad)?;
        q += 10;
        let raw = d.get(pos..pos + packed as usize).ok_or_else(bad)?;
        pos += packed as usize;
        let (mine, others): (Vec<Patch>, Vec<Patch>) = patches.into_iter().partition(|p| (start..start + size as u64).contains(&p.offset));
        patches = others;
        if mine.is_empty() {
            body.extend(raw);
        } else {
            let mut data = match block_flags & 0x3f {
                0 => raw.to_vec(),
                2 | 3 => lz4_block(raw, size as usize).ok_or_else(bad)?,
                c => return Err(format!("unsupported compression of the block at {start:#x} ({c})")),
            };
            for p in mine {
                let at = (p.offset - start) as usize;
                let there = data.get_mut(at..at + p.original.len()).ok_or_else(|| format!("the patch at {:#x} crosses a block boundary", p.offset))?;
                if *there != p.original[..] {
                    return Err(format!("unexpected bytes at {:#x}", p.offset));
                }
                there.copy_from_slice(&p.new);
            }
            body.extend(&data);
            (packed, block_flags) = (size, block_flags & !0x3f);
        }
        blocks.extend(size.to_be_bytes());
        blocks.extend(packed.to_be_bytes());
        blocks.extend(block_flags.to_be_bytes());
        start += size as u64;
    }
    if !patches.is_empty() {
        let offsets: Vec<String> = patches.iter().map(|p| format!("{:#x}", p.offset)).collect();
        return Err(format!("offsets beyond the data: {}", offsets.join(", ")));
    }
    let mut new_info = info[..20].to_vec();
    new_info.extend(blocks);
    new_info.extend(&info[q..]);
    let before = align(header.len() + 20);
    let info_end = before + new_info.len();
    let body_start = if padded { info_end.next_multiple_of(16) } else { info_end };
    let mut out = header;
    out.extend(((body_start + body.len()) as u64).to_be_bytes());
    out.extend((new_info.len() as u32).to_be_bytes());
    out.extend((new_info.len() as u32).to_be_bytes());
    out.extend((flags & !0x3f & !0x80).to_be_bytes()); // uncompressed blocks info right after the header
    out.resize(before, 0);
    out.extend(new_info);
    out.resize(body_start, 0);
    out.extend(body);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_ini_values() {
        let set = |text: &str, yaml: &str| set_ini_text(text, &serde_yaml_ng::from_str(yaml).unwrap());
        assert_eq!(set("[A]\r\nx = 1\r\nx=2\r\n\r\n[b]\r\n", "{a: {X: 1920, y: 'True'}, C: {z: 1.10}}"),
            "[A]\r\nx =1920\r\nx=2\r\ny=True\r\n\r\n[b]\r\n[C]\r\nz=1.10\r\n");
        assert_eq!(set("", "{a: {b: c}}"), "[a]\nb=c\n");
        assert_eq!(set("[a]", "{a: {b: c}}"), "[a]\nb=c");
    }

    #[test]
    fn parses_patches() {
        assert_eq!(parse("0x10 0aFF 0b00"), Some(Patch { offset: 16, original: vec![10, 255], new: vec![11, 0] }));
        assert_eq!(parse("16 00 01").unwrap().offset, 16);
        assert!([ "1 00", "1 00 0102", "1 0 1", "x 00 00", "1 00 00 00"].iter().all(|p| parse(p).is_none()));
    }

    #[test]
    fn unpacks_lz4() {
        // 3 literals, then 9 bytes from 3 back
        assert_eq!(lz4_block(b"\x35abc\x03\x00\x10d", 13).unwrap(), b"abcabcabcabcd");
        assert!(lz4_block(b"\x35abc\x03\x00\x10d", 12).is_none() && lz4_block(b"\x30a", 1).is_none());
    }

    #[test]
    fn patches_unityfs() {
        // a bundle of an LZ4 block and an uncompressed one, with or without padding before the blocks
        let bundle = |flags: u32| {
            let mut info = vec![0; 16];
            info.extend(2u32.to_be_bytes());
            for (size, packed, block_flags) in [(13u32, 8u32, 3u16), (4, 4, 0)] {
                info.extend(size.to_be_bytes());
                info.extend(packed.to_be_bytes());
                info.extend(block_flags.to_be_bytes());
            }
            info.extend(b"dirs!");
            let mut d = b"UnityFS\0\0\0\0\x085.x.x\x002021.3.28f1\0".to_vec();
            let size_at = d.len();
            d.extend([0; 8]);
            d.extend((info.len() as u32).to_be_bytes().repeat(2));
            d.extend(flags.to_be_bytes());
            d.resize(d.len().next_multiple_of(16), 0);
            d.extend(info);
            if flags & 0x200 != 0 {
                d.resize(d.len().next_multiple_of(16), 0);
            }
            d.extend(b"\x35abc\x03\x00\x10dwxyz");
            let size = (d.len() as u64).to_be_bytes();
            d[size_at..size_at + 8].copy_from_slice(&size);
            d
        };
        for flags in [0x40, 0x240] {
            let patched = patch_unityfs(&bundle(flags), vec![parse("0x3 61 62").unwrap()]).unwrap();
            assert!(patched.ends_with(b"abcbbcabcabcdwxyz"));
            assert_eq!(patched.len() - 17, if flags == 0x240 { 112 } else { 109 });
            // it can be read again
            let again = patch_unityfs(&patched, vec![parse("0x3 62 61").unwrap(), parse("14 78 58").unwrap()]).unwrap();
            assert!(again.ends_with(b"abcabcabcabcdwXyz") && again.len() == patched.len());
        }
    }
}
