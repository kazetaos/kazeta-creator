//! Downloads, cart builds, and writes to and checks of drives, done one after the other in the order they were
//! asked for.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use crate::builds;
use crate::catalog::{has_library, store_title};
use crate::command::{Task, lock};
use crate::media::{self, Drive, Volume};
use crate::places::Places;
use crate::recipes::{Recipe, SourceDirs, base_game};
use crate::store::Stores;
use crate::verify::{self, Checker};

pub enum Action {
    /// Get a recipe's files from its store
    Download(Recipe),
    /// Make a recipe's cart, getting its files first if needed
    Make(Recipe),
    /// Copy a cart to a file system on a drive, with its runtime if given
    Copy { cart: PathBuf, hash: Option<String>, runtime: Option<PathBuf>, drive: Drive, volume: String, eject: bool },
    /// Write a cart over a whole drive
    Flash { cart: PathBuf, hash: Option<String>, drive: Drive },
    /// Check the carts on a drive's file system, or the cart flashed there
    Verify { drive: Drive, volume: String, eject: bool },
}

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Queued,
    Running,
    /// With a message on what was done
    Done(String),
    /// Made, but not the cart the recipe was tested with, or the recipe has no hash to tell. For a
    /// check of a drive: something on it can't be told to be intact
    Unverified(String),
    Failed(String),
}

pub struct Job {
    pub id: u64,
    pub title: String,
    pub action: Action,
    pub task: Arc<Task>,
    pub state: Mutex<State>,
}

impl Job {
    pub fn is_active(&self) -> bool {
        matches!(*lock(&self.state), State::Queued | State::Running)
    }

    /// Whether the job is about this recipe
    pub fn is_for(&self, recipe: &Recipe) -> bool {
        matches!(&self.action, Action::Download(r) | Action::Make(r) if r.full_id() == recipe.full_id())
    }

    /// Whether the job uses this cart, so it can't be deleted meanwhile
    pub fn uses(&self, cart: &str, recipes: &[Recipe]) -> bool {
        match &self.action {
            Action::Copy { cart: c, .. } | Action::Flash { cart: c, .. } => c.file_name().is_some_and(|n| n == cart),
            Action::Make(r) => base_game(r, recipes).and_then(Recipe::output_name).as_deref() == Some(cart),
            Action::Download(_) | Action::Verify { .. } => false,
        }
    }

    pub fn progress(&self) -> Option<f32> {
        lock(&self.task.progress).or_else(|| lock(&self.task.term).progress())
    }
}

pub struct Queue {
    pub jobs: Vec<Arc<Job>>,
    next: u64,
    tx: mpsc::Sender<Arc<Job>>,
}

struct Context {
    places: Places,
    recipes: Arc<Vec<Recipe>>,
    dirs: SourceDirs,
    stores: Stores,
}

/// A cart or runtime that was made
struct Made {
    file: PathBuf,
    /// Why it isn't verified
    doubt: Option<String>,
}

impl Queue {
    /// `changed` is called when a job starts or ends
    pub fn new(places: Places, recipes: Arc<Vec<Recipe>>, dirs: SourceDirs, stores: Stores, changed: impl Fn() + Send + 'static) -> Queue {
        let (tx, rx) = mpsc::channel::<Arc<Job>>();
        let ctx = Context { places, recipes, dirs, stores };
        thread::spawn(move || {
            for job in rx {
                if !job.task.is_cancelled() {
                    *lock(&job.state) = State::Running;
                    changed();
                }
                let result = if job.task.is_cancelled() { Err("Cancelled".into()) } else { ctx.run(&job) };
                if let Err(e) = &result {
                    job.task.say(&format!("Failed: {e}"));
                }
                *lock(&job.state) = match result {
                    Ok(done) => done,
                    Err(e) => State::Failed(e),
                };
                changed();
            }
        });
        Queue { jobs: Vec::new(), next: 0, tx }
    }

    pub fn add(&mut self, title: String, action: Action) -> u64 {
        self.next += 1;
        let job = Arc::new(Job {
            id: self.next, title, action, task: Arc::new(Task::default()), state: Mutex::new(State::Queued),
        });
        self.jobs.push(job.clone());
        let _ = self.tx.send(job);
        self.next
    }

    pub fn is_active(&self) -> bool {
        self.jobs.iter().any(|j| j.is_active())
    }
}

impl Context {
    fn run(&self, job: &Job) -> Result<State, String> {
        let task = &job.task;
        let done = match &job.action {
            Action::Download(recipe) => {
                self.download(task, recipe)?;
                "Files downloaded".into()
            }
            Action::Make(recipe) => {
                if let Some(base) = base_game(recipe, &self.recipes) {
                    if self.places.made(base).is_none() {
                        task.say(&format!("{} is DLC: making {} first", recipe.name, base.name));
                        if let Some(doubt) = self.make(task, base)?.doubt {
                            return Err(format!("{} has to be verified before its DLC can be made: {doubt}", base.name));
                        }
                    }
                }
                let made = self.make(task, recipe)?;
                if let Some(doubt) = made.doubt {
                    task.say(&format!("Made {}, not verified: {doubt}", made.file.display()));
                    return Ok(State::Unverified(format!("Made, not verified: {doubt}")));
                }
                format!("Made {}", made.file.display())
            }
            Action::Copy { cart, hash, runtime, drive, volume, eject } => {
                self.copy(task, cart, hash.as_deref(), runtime.as_deref(), drive, volume)?;
                if *eject {
                    media::eject(drive).map_err(|e| format!("Copied, but the drive isn't safe to remove yet: {e}"))?;
                    format!("Copied to {}, which can be removed", drive.name)
                } else {
                    format!("Copied to {}", drive.name)
                }
            }
            Action::Verify { drive, volume, eject } => return self.verify(task, drive, volume, *eject),
            Action::Flash { cart, hash, drive } => {
                task.say(&format!("Writing {} over {} ({})", cart.display(), drive.name, drive.device));
                let device = media::open_for_flash(drive)?;
                media::flash(cart, device, drive.size, hash.as_deref(), &mut |p| {
                    *lock(&task.progress) = Some(p);
                    !task.is_cancelled()
                })?;
                task.say("Written and checked");
                format!("Written to {}, which can be removed", drive.name)
            }
        };
        Ok(State::Done(done))
    }

    fn download(&self, task: &Arc<Task>, recipe: &Recipe) -> Result<(), String> {
        let missing = self.dirs.missing(recipe);
        if missing.is_empty() {
            return Ok(());
        }
        let list = |m: &[PathBuf]| m.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
        if !has_library(&recipe.provider) {
            return Err(format!("Get these from {} yourself: {}", store_title(&recipe.provider), list(&missing)));
        }
        self.stores.download(recipe, &self.dirs, task)?;
        let missing = self.dirs.missing(recipe);
        if missing.is_empty() { Ok(()) } else { Err(format!("Still missing: {}", list(&missing))) }
    }

    fn make(&self, task: &Arc<Task>, recipe: &Recipe) -> Result<Made, String> {
        self.download(task, recipe)?;
        // what kazeta-creator leaves behind when it fails can be as large as the game
        let leftovers: Vec<PathBuf> = ["", "_download", "_staging", "_tmp", ".kzp"].iter()
            .map(|s| self.places.creator.join(format!("{}{}", recipe.id, s)))
            .filter(|p| !p.exists()).collect();
        let result = self.build(task, recipe);
        if !matches!(&result, Ok(Made { doubt: None, .. })) && recipe.extends.is_none() {
            leftovers.iter().filter(|p| !has_mounts(p)).for_each(|p| {
                let _ = if p.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) };
            });
        }
        result
    }

    fn build(&self, task: &Arc<Task>, recipe: &Recipe) -> Result<Made, String> {
        // the messages about an earlier cart of the same job (a DLC's base game) don't count
        let ok = |task: &Task| lock(&task.term).lines().iter().filter(|l| l.starts_with("OK: xxh3sum matches")).count();
        let before = ok(task);
        let mut lent = Vec::new();
        if let Some((cart, name)) = base_game(recipe, &self.recipes).and_then(|b| Some((self.places.made(b)?, b.output_name()?))) {
            lent.push(self.places.lend(&cart, &name)?);
        }
        if let Some(name) = recipe.runtime.as_ref().filter(|_| recipe.needs_runtime) {
            let file = self.places.runtime(name).ok_or_else(|| format!("Making this cart needs the {name} runtime in {}", self.places.runtimes.display()))?;
            lent.push(self.places.lend(&file, &format!("{name}.kzr"))?);
        }
        task.run(&self.places.creator, "kazeta-creator", &[&recipe.full_id()])?;
        drop(lent);
        let verified = ok(task) > before;
        // kazeta-creator also ends normally when the hash differs. Its last message then has the actual one
        let hash = if verified { recipe.hash.clone() } else {
            lock(&task.term).lines().iter().rev()
                .find_map(|l| l.strip_prefix("Actual: ").or(l.strip_prefix("WARNING: recipe has no xxh3sum; build not verified: ")))
                .map(|h| h.trim().to_string())
        };
        let hash = hash.filter(|h| h.len() >= 5 && h.is_ascii()).ok_or("kazeta-creator didn't say what it made, see the log")?;
        let name = if recipe.is_runtime { format!("{}.kzr", recipe.id) } else { format!("{}_{}.kzp", recipe.id, &hash[..5]) };
        let mut file = self.places.creator.join(name);
        if !file.is_file() {
            return Err(format!("{} wasn't made, see the log", file.display()));
        }
        if !recipe.is_runtime {
            match self.places.keep(&file) {
                Ok(kept) => file = kept,
                Err(e) => task.say(&format!("{e}. It stays in {}", self.places.creator.display())),
            }
        }
        if let Err(e) = builds::record(&self.places.builds, recipe, &file, (!verified).then_some(&*hash)) {
            task.say(&format!("Can't remember that this file isn't verified: {e}"));
        }
        let doubt = (!verified).then(|| match recipe.hash {
            Some(_) => "its hash differs from the recipe's, the game's files may be another version".into(),
            None => "the recipe has no hash".into(),
        });
        Ok(Made { file, doubt })
    }

    fn verify(&self, task: &Task, drive: &Drive, volume: &str, eject: bool) -> Result<State, String> {
        let volume = volume_now(drive, volume)?;
        let checker = Checker { task, places: &self.places, recipes: &self.recipes, builds: builds::Builds::load(&self.places.builds) };
        let results = if volume.is_cart() {
            let mut device = media::open_for_read(drive, &volume)?;
            checker.flashed(&mut device, volume.size).map(|v| vec![("the flashed cart".to_string(), v)])
        } else {
            checker.files(&media::mount(&volume)?)
        };
        // a drive that was pulled out reads like a damaged one
        volume_now(drive, &volume.id)?;
        if eject && let Err(e) = media::eject(drive) {
            task.say(&format!("The drive isn't safe to remove yet: {e}"));
        }
        verify::summary(&results?)
    }

    fn copy(&self, task: &Task, cart: &Path, hash: Option<&str>, runtime: Option<&Path>, drive: &Drive, volume: &str) -> Result<(), String> {
        let volume = &volume_now(drive, volume)?;
        let root = media::mount(volume)?;
        // the volume again, as its free space is only known once mounted
        let free = media::drives()?.iter().flat_map(|d| &d.volumes).find(|v| v.id == volume.id).and_then(|v| v.free);
        let content = root.join("kazeta/content");
        let mut files = vec![(cart, content.clone(), hash)];
        if let Some(r) = runtime {
            files.push((r, root.join("kazeta/runtimes"), None));
        }
        let size = |p: &Path| fs::metadata(p).map(|m| m.len()).map_err(|e| format!("{}: {}", p.display(), e));
        let mut sizes = Vec::new();
        for (file, _, _) in &files {
            let size = size(file)?;
            if media::max_file_size(&volume.fs).is_some_and(|max| size > max) {
                return Err(format!("{} is larger than 4 GB, which the drive's FAT32 file system can't hold", file.display()));
            }
            sizes.push(size);
        }
        let total: u64 = sizes.iter().sum();
        if free.is_some_and(|f| f < total) {
            return Err(format!("Not enough space: {} needed, {} free", media::size_text(total), media::size_text(free.unwrap_or(0))));
        }
        let mut before = 0;
        for ((file, dir, hash), size) in files.iter().zip(&sizes) {
            task.say(&format!("Copying {} to {}", file.display(), dir.display()));
            media::copy(file, dir, *hash, &mut |p| {
                *lock(&task.progress) = Some((before as f32 + p * *size as f32) / total.max(1) as f32);
                !task.is_cancelled()
            })?;
            before += size;
        }
        task.say("Copied and checked");
        Ok(())
    }
}

/// The volume as it is now, if the drive is still the one that was chosen
fn volume_now(drive: &Drive, volume: &str) -> Result<Volume, String> {
    media::drives()?.into_iter().filter(|d| d.id == drive.id).flat_map(|d| d.volumes).find(|v| v.id == volume)
        .ok_or_else(|| format!("{} was removed or changed since it was chosen", drive.name))
}

/// Whether anything is mounted at or below a path: deleting it would delete through the mount
fn has_mounts(path: &Path) -> bool {
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    mounts.lines().filter_map(|l| l.split(' ').nth(1))
        .any(|m| Path::new(&m.replace("\\040", " ")).starts_with(path))
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use super::*;

    fn wait_until_idle(queue: &Queue, max: Duration) {
        let start = std::time::Instant::now();
        while queue.is_active() && start.elapsed() < max {
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// A creator directory with a stand-in for kazeta-creator, and the files of some recipes
    fn creator(name: &str, script: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-{name}", std::process::id()));
        fs::create_dir_all(dir.join("files")).unwrap();
        fs::write(dir.join("kazeta-creator"), script).unwrap();
        files.iter().for_each(|f| fs::write(dir.join("files").join(f), "").unwrap());
        dir
    }

    fn places(dir: &Path) -> Places {
        Places { creator: dir.into(), content: dir.join("content"), runtimes: dir.join("runtimes"), builds: dir.join("builds.json") }
    }

    fn run(dir: &Path, yaml: &str, make: usize) -> State {
        let recipes = Arc::new(crate::recipes::parse(yaml).unwrap());
        let files = dir.join("files");
        let dirs = SourceDirs { files: files.clone(), steam: files.clone(), heroic: files };
        let stores = Stores { config: dir.join("config"), cache: dir.join("cache"), steamcmd: dir.join("steamcmd") };
        let mut q = Queue::new(places(dir), recipes.clone(), dirs, stores, || {});
        q.add("x".into(), Action::Make(recipes[make].clone()));
        wait_until_idle(&q, Duration::from_secs(20));
        let state = lock(&q.jobs[0].state).clone();
        state
    }

    const DB: &str = "
- {name: Game, id: game, provider: gog, platform: linux, xxh3sum: aaaaabbbbb, sources: [{uri: 'file://g.zip'}]}
- {name: More, id: more, provider: gog, platform: linux, xxh3sum: cccccddddd, extends: game}
- {name: Other, id: other, provider: humble, platform: linux, xxh3sum: aaaaabbbbb, sources: [{uri: 'file://o.zip'}]}
";
    const GOOD: &str = "
import sys, os
i = sys.argv[1].split(':')[0]
if i == 'more' and not os.path.exists('game_aaaaa.kzp'): sys.exit('ERROR: no base')
open(i + {'game': '_aaaaa', 'more': '_ccccc'}[i] + '.kzp', 'w').write('x')
print('OK: xxh3sum matches: x')
";

    #[test]
    fn makes_the_base_game_first() {
        let dir = creator("base", GOOD, &["g.zip"]);
        assert!(matches!(run(&dir, DB, 1), State::Done(m) if m.ends_with("more_ccccc.kzp")));
        // both are kept in the content directory, and the base game was only lent to kazeta-creator
        assert_eq!(fs::read_dir(dir.join("content")).unwrap().count(), 2);
        assert!(fs::symlink_metadata(dir.join("game_aaaaa.kzp")).is_err() && !dir.join("more_ccccc.kzp").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_different_hash_is_not_verified() {
        let bad = "import os, sys\nid = sys.argv[1].split(':')[0]\nos.mkdir(id + '_staging')\n\
            print('ERROR: xxh3sum mismatch: x.kzp\\nExpect: aaaaabbbbb\\nActual: fffff00000000000')\nopen(id + '_fffff.kzp','w')";
        let dir = creator("hash", bad, &["g.zip"]);
        fs::create_dir(dir.join("game_tmp")).unwrap(); // not this build's
        assert!(matches!(run(&dir, DB, 0), State::Unverified(m) if m.contains("differs")));
        assert!(!dir.join("game_staging").exists() && dir.join("game_tmp").exists());
        let recipes = crate::recipes::parse(DB).unwrap();
        let found = builds::Builds::load(&dir.join("builds.json")).unverified(&[&dir.join("content"), &dir], &recipes);
        assert_eq!(found[0].as_ref().unwrap().hash.as_deref(), Some("fffff00000000000"));
        // DLC needs the tested cart of its base game
        assert!(matches!(run(&dir, DB, 1), State::Failed(m) if m.contains("Game has to be verified")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lends_the_runtime_for_winetricks() {
        let made = "assert open('windows.kzr').read() == 'rt'\nprint('OK: xxh3sum matches')\nopen('t_aaaaa.kzp','w')";
        let dir = creator("tricks", made, &[]);
        let db = "- {name: T, id: t, provider: gog, platform: windows, xxh3sum: aaaaabbbbb, runtime: windows, tricks: x}";
        assert!(matches!(run(&dir, db, 0), State::Failed(m) if m.contains("needs the windows runtime")));
        fs::create_dir(dir.join("runtimes")).unwrap();
        fs::write(dir.join("runtimes/windows-3.0.kzr"), "rt").unwrap();
        assert!(matches!(run(&dir, db, 0), State::Done(_)));
        assert!(fs::symlink_metadata(dir.join("windows.kzr")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_recipe_without_a_hash_is_not_verified() {
        let made = "print('WARNING: recipe has no xxh3sum; build not verified: 1234500000000000')\nopen('new_12345.kzp','w')";
        let dir = creator("nohash", made, &[]);
        let db = "- {name: New, id: new, provider: gog, platform: linux}";
        assert!(matches!(run(&dir, db, 0), State::Unverified(m) if m.contains("no hash")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reports_missing_files() {
        let dir = creator("missing", GOOD, &[]);
        assert!(matches!(run(&dir, DB, 0), State::Failed(m) if m == "Not signed in to GOG"));
        assert!(matches!(run(&dir, DB, 2), State::Failed(m) if m.contains("from Humble yourself") && m.contains("o.zip")));
        fs::remove_dir_all(dir).unwrap();
    }
}
