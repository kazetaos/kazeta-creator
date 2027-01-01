//! Checks the carts and runtimes on a drive: whether what it holds is still what was written.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;

use crate::builds::{Builds, hash_in_name};
use crate::checksums::{Checksums, Mark};
use crate::command::{Task, lock};
use crate::jobs::State;
use crate::media::{self, size_text};
use crate::places::Places;
use crate::recipes::Recipe;

/// A cart or runtime that was checked
#[derive(Clone, Debug)]
pub struct Checked {
    /// From the drive's root; empty for a flashed cart
    pub path: String,
    /// The image's UUID, which is its game's
    pub uuid: Option<String>,
    /// Unknown if it can't be read or is incomplete
    pub hash: Option<String>,
    pub verdict: Verdict,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Known to be as it was made, with how that's known
    Intact(String),
    /// As it was made too, but its recipe makes a newer one
    Older(String),
    /// Nothing tells whether it's as it was made
    Unknown(String),
    Damaged(String),
}

/// What files are compared with
pub struct Checker<'a> {
    pub task: &'a Task,
    pub places: &'a Places,
    pub recipes: &'a [Recipe],
    pub checksums: &'a Checksums,
    pub builds: Builds,
}

impl Checker<'_> {
    /// Checks the carts and runtimes in the file system at `root`. An error means it couldn't be done;
    /// damaged files are in the answer
    pub fn files(&self, root: &Path) -> Result<Vec<Checked>, String> {
        let files = media::carts_on(root).map_err(|e| format!("Can't read the drive: {e}"))?;
        if files.is_empty() {
            return Err("There are no packages or runtimes on this drive".into());
        }
        let sizes: Vec<u64> = files.iter().map(|f| fs::metadata(f).map_or(0, |m| m.len())).collect();
        let total: u64 = sizes.iter().sum();
        let mut before = 0;
        let mut out = Vec::new();
        for (path, size) in files.iter().zip(sizes) {
            let shown = path.strip_prefix(root).unwrap_or(path).display().to_string();
            self.task.say(&format!("Checking {shown} ({})", size_text(size)));
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let (uuid, (hash, verdict)) = match File::open(path) {
                Ok(mut file) => (media::image_uuid(&mut file), self.file(&mut file, &name, size, before, total)?),
                Err(e) => (None, (None, Verdict::Damaged(format!("can't be read: {e}")))),
            };
            self.report(&verdict);
            out.push(Checked { path: shown, uuid, hash, verdict });
            before += size;
        }
        Ok(out)
    }

    fn file(&self, file: &mut File, name: &str, size: u64, before: u64, total: u64) -> Result<(Option<String>, Verdict), String> {
        match media::image_size(file) {
            Ok(Some(image)) if image > size => {
                return Ok((None, Verdict::Damaged(format!("incomplete: {} of {}", size_text(size), size_text(image)))));
            }
            Err(e) => return Ok((None, Verdict::Damaged(format!("can't be read: {e}")))),
            Ok(_) => {}
        }
        Ok(match self.hash(file, size, before, total)? {
            Ok(hash) => {
                let verdict = self.judge(Some(name), size, &hash)?;
                (Some(hash), verdict)
            }
            Err(e) => (None, Verdict::Damaged(e)),
        })
    }

    /// Checks a cart written over a whole drive (or partition) of `size` bytes
    pub fn flashed(&self, device: &mut File, size: u64) -> Result<Checked, String> {
        let image = media::image_size(device).map_err(|e| format!("Can't read the drive: {e}"))?
            .ok_or("There's no cart on this drive")?;
        self.task.say(&format!("Checking the flashed cart ({})", size_text(image)));
        let uuid = media::image_uuid(device);
        let (hash, verdict) = if image > size {
            (None, Verdict::Damaged(format!("incomplete: {} of {}", size_text(size), size_text(image))))
        } else {
            match self.hash(device, image, 0, image)? {
                Ok(hash) => {
                    let verdict = self.judge(None, image, &hash)?;
                    (Some(hash), verdict)
                }
                Err(e) => (None, Verdict::Damaged(e)),
            }
        };
        self.report(&verdict);
        Ok(Checked { path: String::new(), uuid, hash, verdict })
    }

    fn report(&self, verdict: &Verdict) {
        self.task.say(&match verdict {
            Verdict::Intact(m) | Verdict::Older(m) => format!("  OK: {m}"),
            Verdict::Unknown(m) => format!("  Unknown: {m}"),
            Verdict::Damaged(m) => format!("  DAMAGED: {m}"),
        });
    }

    /// The hash of a file on the drive, or why it can't be read. Fails when cancelled
    fn hash(&self, file: &mut File, size: u64, before: u64, total: u64) -> Result<Result<String, String>, String> {
        let result = media::read_back(file, size, &mut |n| {
            *lock(&self.task.progress) = Some((before + n) as f32 / total.max(1) as f32);
            !self.task.is_cancelled()
        });
        match result {
            Ok(hash) => Ok(Ok(format!("{hash:016x}"))),
            Err(e) if e.kind() == ErrorKind::Interrupted => Err("Cancelled".into()),
            Err(e) => Ok(Err(format!("can't be read: {e}"))),
        }
    }

    /// What a file's hash tells. `name` is None for a flashed cart
    fn judge(&self, name: Option<&str>, size: u64, hash: &str) -> Result<Verdict, String> {
        if let Some(r) = self.recipes.iter().find(|r| r.hash.as_deref() == Some(hash)) {
            return Ok(Verdict::Intact(format!("{}, verified", r.full_id())));
        }
        if let Some((found, recipe)) = self.checksums.find(hash, self.recipes) {
            let id = &found.recipe;
            if found.mark == Mark::Released {
                return Ok(Verdict::Intact(format!("{id}, the released version")));
            }
            let mut text = format!("{id}, verified, the version from {}", found.since);
            if let Mark::Withdrawn(reason) = &found.mark {
                text += &format!(", which has a known problem: {reason}");
            }
            return Ok(match recipe {
                Some(r) if r.hash.is_some() => Verdict::Older(format!("{text}. Its recipe builds a newer one")),
                Some(_) => Verdict::Intact(format!("{text}. Its recipe has changed since, and has no checksum yet")),
                None => Verdict::Intact(format!("{text}. There's no recipe for it anymore")),
            });
        }
        if let Some(recipe) = self.builds.recipe_of(hash) {
            return Ok(Verdict::Intact(format!("{recipe}, as built here, but not the recipe's verified one")));
        }
        let Some(name) = name else {
            return Ok(Verdict::Unknown(format!("matches no recipe: it's damaged, or was made from another version (checksum {hash})")));
        };
        if let Some(start) = hash_in_name(name) {
            return Ok(if hash.starts_with(start) {
                Verdict::Intact("matches the checksum in its name, but no recipe".into())
            } else {
                Verdict::Damaged(format!("its checksum is {hash}, but its name says {start}…"))
            });
        }
        // runtimes have no hash in their name, and released ones can differ from the recipe's
        let mut differs = false;
        for copy in [&self.places.runtimes, &self.places.content, &self.places.creator].iter().map(|d| d.join(name)) {
            let Ok(mut file) = File::open(&copy) else { continue };
            if file.metadata().is_ok_and(|m| m.len() == size) {
                match media::read_back(&mut file, size, &mut |_| !self.task.is_cancelled()) {
                    Ok(h) if format!("{h:016x}") == hash => {
                        return Ok(Verdict::Intact(format!("same as {}", copy.display())));
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => return Err("Cancelled".into()),
                    _ => {}
                }
            }
            differs = true;
        }
        Ok(Verdict::Unknown(if differs {
            format!("differs from this computer's copy: it's damaged, or another build (checksum {hash})")
        } else {
            format!("there's nothing to compare it with (checksum {hash})")
        }))
    }
}

/// The outcome of the whole check
pub fn summary(results: &[Checked]) -> Result<State, String> {
    let list = |f: fn(&Verdict) -> bool| results.iter().filter(|c| f(&c.verdict)).map(|c| if c.path.is_empty() { "the flashed cart" } else { &c.path }).collect::<Vec<_>>();
    let damaged = list(|v| matches!(v, Verdict::Damaged(_)));
    let unknown = list(|v| matches!(v, Verdict::Unknown(_)));
    let count = match results.len() { 1 => "1 file".into(), n => format!("{n} files") };
    if !damaged.is_empty() {
        return Err(format!("{} of {count} damaged: {}", damaged.len(), damaged.join(", ")));
    }
    Ok(if unknown.is_empty() {
        let older = list(|v| matches!(v, Verdict::Older(_)));
        let update = if older.is_empty() { String::new() } else { format!(". Newer versions can be built of {}: {}", older.len(), older.join(", ")) };
        State::Done(format!("{count} checked, no damage found{update}"))
    } else {
        State::Unverified(format!("Can't tell whether {} of {count} is damaged, see the log: {}", unknown.len(), unknown.join(", ")))
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn hash(data: &[u8]) -> String {
        format!("{:016x}", xxhash_rust::xxh3::xxh3_64(data))
    }

    /// An EROFS superblock with some data: `blocks` of 4 KiB
    fn image(blocks: u32, fill: u8) -> Vec<u8> {
        let mut d = vec![fill; blocks as usize * 4096];
        d[1024..1152].fill(0);
        d[1024..1028].copy_from_slice(&0xe0f5_e1e2u32.to_le_bytes());
        d[1036] = 12;
        d[1060..1064].copy_from_slice(&blocks.to_le_bytes());
        d
    }

    struct Setup {
        dir: PathBuf,
        places: Places,
        task: Task,
        checksums: Checksums,
    }

    impl Setup {
        fn new(name: &str) -> Setup {
            let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-{name}", std::process::id()));
            for d in ["creator", "content", "runtimes", "drive/kazeta/content", "drive/kazeta/runtimes"] {
                fs::create_dir_all(dir.join(d)).unwrap();
            }
            let places = Places { creator: dir.join("creator"), content: dir.join("content"), runtimes: dir.join("runtimes"), builds: dir.join("b.json"), collection: dir.join("m.json"), output: None };
            Setup { dir, places, task: Task::default(), checksums: Checksums::default() }
        }

        fn checker<'a>(&'a self, recipes: &'a [Recipe]) -> Checker<'a> {
            Checker { task: &self.task, places: &self.places, recipes, checksums: &self.checksums, builds: Builds::load(&self.places.builds) }
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn checks_files() {
        let s = Setup::new("verify");
        let drive = s.dir.join("drive");
        let content = drive.join("kazeta/content");
        let good = image(3, 1);
        let recipes = crate::recipes::parse(&format!("- {{name: A, id: a, provider: gog, platform: linux, xxh3sum: '{}'}}", hash(&good))).unwrap();
        let check = || s.checker(&recipes).files(&drive);
        assert!(check().unwrap_err().contains("no packages"));

        fs::write(drive.join("renamed.kzp"), &good).unwrap();
        let old = image(3, 2);
        fs::write(content.join(format!("a_{}.kzp", &hash(&old)[..5])), &old).unwrap();
        fs::write(content.join("._a_12345.kzp"), "not a cart").unwrap();
        fs::write(drive.join("kazeta/runtimes/r-1.0.kzr"), image(2, 3)).unwrap();
        fs::write(s.places.runtimes.join("r-1.0.kzr"), image(2, 3)).unwrap();
        let results = check().unwrap();
        assert_eq!(results.len(), 3);
        assert!(results.iter().all(|c| matches!(c.verdict, Verdict::Intact(_))), "{results:?}");
        assert!(matches!(summary(&results), Ok(State::Done(m)) if m.starts_with("3 files")));
        assert_eq!(*lock(&s.task.progress), Some(1.0));

        // another build of the runtime isn't necessarily damaged
        fs::write(s.places.runtimes.join("r-1.0.kzr"), image(2, 4)).unwrap();
        assert!(matches!(summary(&check().unwrap()), Ok(State::Unverified(m)) if m.contains("1 of 3") && m.contains("r-1.0.kzr")));

        // a changed byte, and a file cut short
        let mut bad = good.clone();
        bad[9000] ^= 1;
        fs::write(content.join(format!("a_{}.kzp", &hash(&good)[..5])), &bad).unwrap();
        fs::write(drive.join("short.kzp"), &good[..8192]).unwrap();
        let e = summary(&check().unwrap()).unwrap_err();
        assert!(e.starts_with("2 of 5 files damaged") && e.contains("short.kzp"), "{e}");

        s.task.cancel();
        assert_eq!(check().unwrap_err(), "Cancelled");
    }

    #[test]
    fn accepts_the_released_runtime() {
        let mut s = Setup::new("verify-released");
        s.checksums = Checksums::parse("0019c1c9a7a7cb10 windows-3.0 2026-11-09 released");
        let recipes = crate::recipes::parse("- {name: W, id: windows-3.0, kind: runtime, xxh3sum: cfa7e28a8df005e2}").unwrap();
        let judge = |hash| s.checker(&recipes).judge(Some("windows-3.0.kzr"), 1, hash).unwrap();
        assert!(matches!(judge("cfa7e28a8df005e2"), Verdict::Intact(_)));
        assert!(matches!(judge("0019c1c9a7a7cb10"), Verdict::Intact(m) if m.contains("released")));
        assert!(matches!(judge("0019c1c9a7a7cb11"), Verdict::Unknown(_)));
    }

    #[test]
    fn knows_older_versions() {
        let mut s = Setup::new("verify-older");
        let (old, gone, bad) = (image(3, 1), image(3, 2), image(3, 3));
        s.checksums = Checksums::parse(&format!("{} a:gog:linux 2026-06-10\n{} g:gog:linux 2026-06-11\n{} a:gog:linux 2026-06-12 withdrawn no sound\n",
            hash(&old), hash(&gone), hash(&bad)));
        let recipes = crate::recipes::parse("- {name: A, id: a, provider: gog, platform: linux, xxh3sum: aaaaa00000000000}").unwrap();
        let drive = s.dir.join("drive");
        // (also under names that don't have their hash)
        for (name, data) in [("bad.kzp", &bad), ("gone.kzp", &gone), ("old.kzp", &old)] {
            fs::write(drive.join(name), data).unwrap();
        }
        let results = s.checker(&recipes).files(&drive).unwrap();
        assert!(matches!(&results[0].verdict, Verdict::Older(m) if m.contains("no sound")), "{results:?}");
        assert!(matches!(&results[1].verdict, Verdict::Intact(m) if m.contains("no recipe")), "{results:?}");
        assert!(matches!(&results[2].verdict, Verdict::Older(m) if m.contains("2026-06-10")), "{results:?}");
        assert!(matches!(summary(&results), Ok(State::Done(m)) if m.ends_with("of 2: bad.kzp, old.kzp")));

        let path = s.dir.join("device");
        fs::write(&path, &old).unwrap();
        let flashed = s.checker(&recipes).flashed(&mut File::open(&path).unwrap(), old.len() as u64).unwrap();
        assert!(matches!(flashed.verdict, Verdict::Older(_)));
    }

    #[test]
    fn checks_flashed_carts() {
        let s = Setup::new("verify-flashed");
        let good = image(3, 1);
        let recipes = crate::recipes::parse(&format!("- {{name: A, id: a, provider: gog, platform: linux, xxh3sum: '{}'}}", hash(&good))).unwrap();
        let path = s.dir.join("device");
        let check = |data: &[u8]| {
            fs::write(&path, data).unwrap();
            s.checker(&recipes).flashed(&mut File::open(&path).unwrap(), data.len() as u64).map(|c| c.verdict)
        };
        // what follows the cart on the drive doesn't count
        let mut device = good.clone();
        device.extend([0xaa; 10000]);
        assert!(matches!(check(&device), Ok(Verdict::Intact(_))));
        device[9000] ^= 1;
        assert!(matches!(check(&device), Ok(Verdict::Unknown(_))));
        assert!(matches!(check(&good[..8192]), Ok(Verdict::Damaged(_))));
        assert!(check(&[0; 8192]).unwrap_err().contains("no cart"));
    }
}
