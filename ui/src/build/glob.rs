//! File name patterns, as Python's `glob` and `fnmatch` match them, which recipes were written for:
//! `*` doesn't match hidden files, and `**` is no more than `*`.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Characters, with the bytes of names that aren't UTF-8 as characters of their own
fn chars(name: &OsStr) -> Vec<u32> {
    let mut out = Vec::new();
    for chunk in name.as_encoded_bytes().utf8_chunks() {
        out.extend(chunk.valid().chars().map(|c| c as u32));
        out.extend(chunk.invalid().iter().map(|b| 0xdc00 + *b as u32));
    }
    out
}

pub fn matches(name: &OsStr, pattern: &str) -> bool {
    match_chars(&chars(name), &pattern.chars().map(|c| c as u32).collect::<Vec<_>>())
}

fn match_chars(name: &[u32], pattern: &[u32]) -> bool {
    const STAR: u32 = '*' as u32;
    const ANY: u32 = '?' as u32;
    const OPEN: u32 = '[' as u32;
    // (where to go on after the last *, when what follows it doesn't match)
    let (mut n, mut p, mut retry) = (0, 0, None);
    loop {
        let step = match pattern.get(p) {
            Some(&STAR) => {
                retry = Some((n, p + 1));
                p += 1;
                continue;
            }
            None if n == name.len() => return true,
            None => None,
            Some(_) if n == name.len() => return false,
            Some(&ANY) => Some(p + 1),
            Some(&OPEN) => match set(&pattern[p + 1..]) {
                Some((set, len)) => in_set(name[n], set).then_some(p + 1 + len),
                None => (name[n] == OPEN).then_some(p + 1),
            },
            Some(c) => (name[n] == *c).then_some(p + 1),
        };
        match (step, retry) {
            (Some(next), _) => (n, p) = (n + 1, next),
            (None, Some((from, after))) if from < name.len() => {
                retry = Some((from + 1, after));
                (n, p) = (from + 1, after);
            }
            _ => return false,
        }
    }
}

/// The set after a `[` and its length with the `]`, None when it isn't closed
fn set(pattern: &[u32]) -> Option<(&[u32], usize)> {
    let start = usize::from(pattern.first() == Some(&('!' as u32)));
    // (a ] that comes first is one of the characters)
    let end = pattern.iter().skip(start + 1).position(|c| *c == ']' as u32)? + start + 1;
    Some((&pattern[..end], end + 1))
}

fn in_set(c: u32, set: &[u32]) -> bool {
    let (set, negated) = match set.first() {
        Some(&n) if n == '!' as u32 => (&set[1..], true),
        _ => (set, false),
    };
    let (mut i, mut found) = (0, false);
    while i < set.len() {
        if i + 2 < set.len() && set[i + 1] == '-' as u32 {
            found |= (set[i]..=set[i + 2]).contains(&c);
            i += 3;
        } else {
            found |= set[i] == c;
            i += 1;
        }
    }
    found != negated
}

/// The files matching a pattern below a directory, in the order the directory lists them
pub fn glob(root: &Path, pattern: &str) -> Vec<PathBuf> {
    let parts: Vec<&str> = pattern.trim_end_matches('/').split('/').filter(|p| !p.is_empty()).collect();
    let mut found = vec![root.to_path_buf()];
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        if !part.contains(['*', '?', '[']) {
            found = found.into_iter().map(|d| d.join(part)).filter(|p| !last || fs::symlink_metadata(p).is_ok()).collect();
            continue;
        }
        found = found.iter().flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten())
            .filter(|e| part.starts_with('.') || !e.file_name().as_encoded_bytes().starts_with(b"."))
            .filter(|e| matches(&e.file_name(), part))
            .map(|e| e.path()).filter(|p| last || p.is_dir()).collect();
    }
    if pattern.ends_with('/') {
        found.retain(|p| p.is_dir());
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_like_python() {
        let m = |n: &str, p: &str| matches(OsStr::new(n), p);
        for (name, pattern) in [("a.dll", "*.dll"), ("a.b.dll", "*.dll"), ("abc", "a?c"), ("abc", "[a-c]b[!d]"), ("]", "[]]"), ("a[1", "a[1"),
                                ("", "*"), ("aXbXc", "a*b*c"), ("x-", "x[a-]"), ("é", "?")] {
            assert!(m(name, pattern), "{name} {pattern}");
        }
        for (name, pattern) in [("a.DLL", "*.dll"), ("abc", "a?"), ("abc", "[!a]bc"), ("ab", "a"), ("a", "ab")] {
            assert!(!m(name, pattern), "{name} {pattern}");
        }
    }

    #[test]
    fn globs() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-{}-glob", std::process::id()));
        for f in ["a/x.txt", "a/.hidden", "b/x.txt", "b/c/y.txt", "x.txt"] {
            fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            fs::write(dir.join(f), "").unwrap();
        }
        let g = |p: &str| {
            let mut v: Vec<String> = glob(&dir, p).iter().map(|f| f.strip_prefix(&dir).unwrap().display().to_string()).collect();
            v.sort();
            v
        };
        assert_eq!(g("*"), ["a", "b", "x.txt"]);
        assert_eq!(g("*/x.txt"), ["a/x.txt", "b/x.txt"]);
        assert_eq!(g("a/*"), ["a/x.txt"]);
        assert_eq!(g("a/.*"), ["a/.hidden"]);
        assert_eq!(g("**/*.txt"), ["a/x.txt", "b/x.txt"]);
        assert_eq!(g("*/"), ["a", "b"]);
        assert_eq!(g("b/c/y.txt"), ["b/c/y.txt"]);
        assert!(g("none").is_empty() && g("none/*").is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
