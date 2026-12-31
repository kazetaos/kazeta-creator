//! Reading the files of games on CD or DVD from the disc in the drive: a file on it (`disc://`), or an
//! image of all of it (`disc-image://`).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use xxhash_rust::xxh3::Xxh3Default;

use crate::command::{Task, lock};
use crate::media::{self, Disc};
use crate::recipes::{Recipe, Source, SourceDirs};
use crate::sources::part_of;

/// The hashes of what was read from discs that are still in, by disc and what was read. StarCraft and Brood
/// War have files with the same name: the wrong disc isn't read again to find that out
static READ: LazyLock<Mutex<HashMap<(String, String), String>>> = LazyLock::new(Default::default);

/// Reads the files a recipe needs from its discs, asking for a disc until it has them all
pub fn read(recipe: &Recipe, dirs: &SourceDirs, task: &Task) -> Result<(), String> {
    let mut asked = String::new();
    // the discs that turned out to be others, for the file they were read for
    let mut wrong = HashSet::new();
    loop {
        let missing: Vec<(PathBuf, &Source)> = dirs.missing(recipe).into_iter()
            .filter_map(|file| dirs.disc_source(recipe, &file).map(|s| (file, s))).collect();
        let Some((_, first)) = missing.first() else { return Ok(()) };
        if task.is_cancelled() {
            return Err("Cancelled".into());
        }
        let name = first.label.as_deref().map_or_else(|| recipe.name.clone(), |l| format!("{} (named “{l}”)", recipe.name));
        let discs = media::discs()?.ok_or_else(|| format!("{} is read from its disc, but no disc drive was found: connect one", recipe.name))?;
        let mut found = false;
        for disc in &discs {
            for (file, source) in &missing {
                let key = (disc.id.clone(), source.uri.clone().unwrap_or_default());
                if !wrong.contains(&key) && may_be(disc, source) {
                    match read_from(disc, source, file, task)? {
                        true => found = true,
                        false => { wrong.insert(key); }
                    }
                }
            }
        }
        if found {
            continue;
        }
        let ask = if discs.is_empty() {
            format!("Insert the disc of {name}")
        } else {
            let names: Vec<String> = discs.iter().map(|d| format!("“{}”", d.label)).collect();
            format!("The disc in the drive ({}) isn't the one this recipe was made with. Insert the disc of {name}, or cancel", names.join(", "))
        };
        if ask != asked {
            task.say(&ask);
            asked = ask;
        }
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(2) && !task.is_cancelled() {
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn may_be(disc: &Disc, source: &Source) -> bool {
    source.label.as_ref().is_none_or(|l| l.eq_ignore_ascii_case(&disc.label))
}

/// Returns whether the disc has what the source needs, now in `file`
fn read_from(disc: &Disc, source: &Source, file: &Path, task: &Task) -> Result<bool, String> {
    let uri = source.uri.clone().unwrap_or_default();
    // (the image's name isn't on the disc)
    let what = if uri.starts_with("disc://") { uri.to_lowercase() } else { "the disc".into() };
    let (key, expected) = ((disc.id.clone(), what), source.xxh3sum.as_ref());
    if let (Some(hash), Some(expected)) = (lock(&READ).get(&key), expected) && hash != expected {
        return Ok(false);
    }
    let name = if disc.label.is_empty() { &disc.name } else { &disc.label };
    let hash = if let Some(path) = uri.strip_prefix("disc://") {
        let Some(mounted) = media::mount_disc(disc)? else { return Ok(false) };
        let result = match find(mounted.path(), path) {
            Some(from) => {
                task.say(&format!("Reading {path} from the disc “{name}”"));
                File::open(&from).map_err(|e| format!("{}: {e}", from.display())).and_then(|from| copy(from, file, expected, task))
            }
            None => return Ok(false),
        };
        result?
    } else {
        task.say(&format!("Reading the disc “{name}”"));
        copy(media::open_disc(disc)?, file, expected, task)?
    };
    let right = expected.is_none_or(|e| *e == hash);
    if !right {
        task.say(&format!("It's another disc, or another edition: the checksum is {hash} instead of {}", expected.map_or("", |e| e)));
    }
    lock(&READ).insert(key, hash);
    Ok(right)
}

/// A file on a disc. Which case its name is in depends on the system that reads the disc
fn find(disc: &Path, path: &str) -> Option<PathBuf> {
    path.split('/').filter(|p| !p.is_empty()).try_fold(disc.to_path_buf(), |dir, name| {
        fs::read_dir(dir).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name)).map(|e| e.path())
    }).filter(|p| p.is_file())
}

/// Copies a file or a whole disc and returns the hash. `to` is only there if it's the expected one
fn copy(mut from: File, to: &Path, expected: Option<&String>, task: &Task) -> Result<String, String> {
    let part = part_of(to);
    let result = (|| {
        let unreadable = |e| format!("The disc can't be read, it may be dirty or scratched: {e}");
        let failed = |e| format!("{}: {e}", to.display());
        let size = from.seek(SeekFrom::End(0)).and_then(|size| from.rewind().map(|_| size)).map_err(unreadable)?;
        fs::create_dir_all(to.parent().unwrap_or(to)).map_err(failed)?;
        let mut out = File::create(&part).map_err(failed)?;
        let mut hash = Xxh3Default::new();
        let mut buf = vec![0; 1 << 20];
        let mut done = 0;
        loop {
            if task.is_cancelled() {
                return Err("Cancelled".into());
            }
            let n = from.read(&mut buf).map_err(unreadable)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(failed)?;
            done += n as u64;
            *lock(&task.progress) = Some(done as f32 / size.max(1) as f32);
        }
        if done != size {
            return Err("The disc can't be read: it ended too early".into());
        }
        let hash = format!("{:016x}", hash.digest());
        if expected.is_none_or(|e| *e == hash) {
            out.sync_all().and_then(|_| fs::rename(&part, to)).map_err(failed)?;
        }
        Ok(hash)
    })();
    *lock(&task.progress) = None;
    let _ = fs::remove_file(&part);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_the_right_disc_only() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-discs", std::process::id()));
        fs::create_dir_all(dir.join("disc/Data")).unwrap();
        fs::write(dir.join("disc/Data/install.exe"), "hello").unwrap();
        let from = find(&dir.join("disc"), "DATA/INSTALL.EXE").unwrap();
        assert!(find(&dir.join("disc"), "DATA").is_none() && find(&dir.join("disc"), "SETUP.EXE").is_none());

        let (to, task) = (dir.join("games/a/INSTALL.EXE"), Task::default());
        let hash = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(b"hello"));
        assert_eq!(copy(File::open(&from).unwrap(), &to, Some(&"0123".into()), &task).unwrap(), hash);
        assert_eq!(fs::read_dir(dir.join("games/a")).unwrap().count(), 0);
        assert_eq!(copy(File::open(&from).unwrap(), &to, Some(&hash), &task).unwrap(), hash);
        assert_eq!(fs::read(&to).unwrap(), b"hello");
        task.cancel();
        assert!(copy(File::open(&from).unwrap(), &to, None, &task).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
