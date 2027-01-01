//! Downloads, cart builds, and writes to and checks of drives, done one after the other in the order they were
//! asked for. Games are played at the same time as those.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use portable_pty::CommandBuilder;

use crate::build::Built;
use crate::builds;
use crate::burn;
use crate::catalog::{has_library, store_title};
use crate::discs;
use crate::checksums::Checksums;
use crate::collection::{Collection, FLASHED, Written, volume_name};
use crate::command::{Task, lock};
use crate::media::{self, Burner, Drive, Volume};
use crate::places::Places;
use crate::play;
use crate::recipes::{Recipe, SourceDirs, base_game};
use crate::store::Stores;
use crate::verify::{self, Checker};

/// The command that makes a cart
pub const BUILD: &str = "__build";

pub enum Action {
    /// Get a recipe's files from its store
    Download(Recipe),
    /// Make a recipe's cart, getting its files first if needed
    Make(Recipe),
    /// Copy a cart to a file system on a drive, with its runtime if given
    Copy { recipe: Recipe, cart: PathBuf, hash: Option<String>, runtime: Option<PathBuf>, drive: Drive, volume: String, eject: bool },
    /// Write a cart over a whole drive
    Flash { recipe: Recipe, cart: PathBuf, hash: Option<String>, drive: Drive },
    /// Burn a game's cart to a disc, with its runtime and DLC
    Burn { recipe: Recipe, files: Vec<burn::Item>, disc: Burner },
    /// Check the carts on a drive's file system, or the cart flashed there
    Verify { drive: Drive, volume: String, eject: bool },
    /// Play a recipe's cart
    Play { cart: PathBuf, recipe: Recipe },
}

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Queued,
    Running,
    /// With a message on what was done
    Done(String),
    /// Made, but not the cart the recipe was tested with, or the recipe has no hash to tell. For a
    /// check of a drive: something on it can't be told to be intact. For a game: it may have failed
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

    /// Whether the job uses this cart or runtime, so it can't be deleted meanwhile
    pub fn uses(&self, cart: &str, recipes: &[Recipe]) -> bool {
        match &self.action {
            Action::Copy { cart: c, runtime, .. } => [Some(c), runtime.as_ref()].into_iter().flatten().any(|f| f.file_name().is_some_and(|n| n == cart)),
            Action::Flash { cart: c, .. } => c.file_name().is_some_and(|n| n == cart),
            Action::Burn { files, .. } => files.iter().any(|f| f.file.file_name().is_some_and(|n| n == cart)),
            Action::Make(r) => base_game(r, recipes).and_then(Recipe::output_name).as_deref() == Some(cart),
            Action::Play { cart: c, recipe } => c.file_name().is_some_and(|n| n == cart)
                || base_game(recipe, recipes).and_then(Recipe::output_name).as_deref() == Some(cart)
                || [Some(recipe), base_game(recipe, recipes)].into_iter().flatten().filter_map(|r| r.runtime.as_deref()).any(|r| media::is_runtime(cart, r)),
            Action::Download(_) | Action::Verify { .. } => false,
        }
    }

    /// Whether the job reads or downloads a recipe's files, so they can't be deleted meanwhile
    pub fn needs_files_of(&self, recipe: &Recipe, recipes: &[Recipe]) -> bool {
        // (DLC can have its base game made first)
        self.is_for(recipe) || matches!(&self.action, Action::Make(r) if base_game(r, recipes).is_some_and(|b| b.full_id() == recipe.full_id()))
    }

    pub fn is_play(&self) -> bool {
        matches!(self.action, Action::Play { .. })
    }

    /// Whether it may be burning a disc, which stopping it can make unusable
    pub fn is_burning(&self) -> bool {
        matches!(self.action, Action::Burn { .. }) && *lock(&self.state) == State::Running
    }

    pub fn progress(&self) -> Option<f32> {
        if self.is_play() {
            return None;
        }
        lock(&self.task.progress).or_else(|| lock(&self.task.term).progress())
    }
}

pub struct Queue {
    pub jobs: Vec<Arc<Job>>,
    next: u64,
    tx: mpsc::Sender<(Arc<Context>, Arc<Job>)>,
    ctx: Arc<Context>,
    changed: Arc<dyn Fn() + Send + Sync>,
}

/// What jobs work with
#[derive(Clone)]
pub struct Context {
    pub places: Places,
    pub recipes: Arc<Vec<Recipe>>,
    pub checksums: Arc<Checksums>,
    pub dirs: SourceDirs,
    pub stores: Stores,
    /// The command that makes a recipe, given its id and a file for the outcome: this program itself
    pub builder: Vec<OsString>,
    /// Whether to make images as before their reproducibility changes (see `build`)
    pub legacy: bool,
}

/// A cart or runtime that was made
struct Made {
    file: PathBuf,
    /// Why it isn't verified
    doubt: Option<String>,
}

impl Queue {
    /// `changed` is called when a job starts or ends
    pub fn new(ctx: Context, changed: impl Fn() + Send + Sync + 'static) -> Queue {
        let (tx, rx) = mpsc::channel::<(Arc<Context>, Arc<Job>)>();
        let (ctx, changed) = (Arc::new(ctx), Arc::new(changed));
        let done = changed.clone();
        thread::spawn(move || {
            for (ctx, job) in rx {
                run_job(&ctx, &job, &*done);
            }
        });
        Queue { jobs: Vec::new(), next: 0, tx, ctx, changed }
    }

    fn job(&mut self, title: String, action: Action) -> Arc<Job> {
        self.next += 1;
        let job = Arc::new(Job {
            id: self.next, title, action, task: Arc::new(Task::default()), state: Mutex::new(State::Queued),
        });
        self.jobs.push(job.clone());
        job
    }

    pub fn add(&mut self, title: String, action: Action) -> u64 {
        let job = self.job(title, action);
        let _ = self.tx.send((self.ctx.clone(), job));
        self.next
    }

    /// For the jobs from now on
    pub fn set_recipes(&mut self, recipes: Arc<Vec<Recipe>>) {
        self.ctx = Arc::new(Context { recipes, ..(*self.ctx).clone() });
    }

    /// Why no game can be played now
    pub fn cannot_play(&self) -> Option<&'static str> {
        self.jobs.iter().any(|j| j.is_active() && j.is_play()).then_some("A game is being played")
    }

    /// Plays a cart right away, without waiting for the jobs before it
    pub fn play(&mut self, title: String, cart: PathBuf, recipe: Recipe) {
        if self.cannot_play().is_some() {
            return;
        }
        let job = self.job(title, Action::Play { cart, recipe });
        let (ctx, changed) = (self.ctx.clone(), self.changed.clone());
        thread::spawn(move || run_job(&ctx, &job, &*changed));
    }

    pub fn is_active(&self) -> bool {
        self.jobs.iter().any(|j| j.is_active())
    }
}

fn run_job(ctx: &Context, job: &Job, changed: &dyn Fn()) {
    if !job.task.is_cancelled() {
        *lock(&job.state) = State::Running;
        changed();
    }
    let result = if job.task.is_cancelled() { Err("Cancelled".into()) } else { ctx.run(&job.task, &job.action) };
    if let Err(e) = &result {
        job.task.say(&format!("Failed: {e}"));
    }
    *lock(&job.state) = match result {
        Ok(done) => done,
        Err(e) => State::Failed(e),
    };
    changed();
}

/// Asks what a recipe needs to know, until the answers can be right. They aren't kept
fn ask(task: &Arc<Task>, recipe: &Recipe) -> Result<Vec<(String, String)>, String> {
    let mut answers = Vec::new();
    for (name, question) in recipe.ask.iter() {
        let mut asked = question.question.clone();
        let answer = loop {
            match question.check(&task.ask(&asked)?) {
                Ok(answer) if !answer.is_empty() => break answer,
                Ok(_) => {}
                Err(e) => asked = format!("{e}. {}", question.question),
            }
        };
        answers.push((name.clone(), answer));
    }
    Ok(answers)
}

/// The builder is a program of its own: this one
pub fn builder() -> Result<Vec<OsString>, String> {
    let program = std::env::current_exe().map_err(|e| format!("can't find this program: {e}"))?;
    Ok(vec![program.into(), BUILD.into()])
}

impl Context {
    pub fn run(&self, task: &Arc<Task>, action: &Action) -> Result<State, String> {
        let done = match action {
            Action::Download(recipe) => {
                self.download(task, recipe)?;
                "The files are ready".into()
            }
            Action::Make(recipe) => {
                // first, as the rest can take long
                let answers = ask(task, recipe)?;
                if let Some(base) = base_game(recipe, &self.recipes).filter(|_| !recipe.personal) {
                    if self.places.made(base).is_none() {
                        task.say(&format!("{} is DLC: building {} first", recipe.name, base.name));
                        if let Some(doubt) = self.make(task, base, &ask(task, base)?)?.doubt {
                            return Err(format!("{} has to be verified before its DLC can be built: {doubt}", base.name));
                        }
                    }
                }
                let made = self.make(task, recipe, &answers)?;
                if let Some(doubt) = made.doubt {
                    task.say(&format!("Built {}, not verified: {doubt}", made.file.display()));
                    return Ok(State::Unverified(format!("Built, not verified: {doubt}")));
                }
                format!("Built {}", made.file.display())
            }
            Action::Copy { recipe, cart, hash, runtime, drive, volume, eject } => {
                self.copy(task, recipe, cart, hash.as_deref(), runtime.as_deref(), drive, volume)?;
                if *eject {
                    media::eject(drive).map_err(|e| format!("Copied, but the drive isn't safe to remove yet: {e}"))?;
                    format!("Copied to {}. You can remove it now", drive.name)
                } else {
                    format!("Copied to {}", drive.name)
                }
            }
            Action::Burn { recipe, files, disc } => return self.burn(task, recipe, files, disc),
            Action::Verify { drive, volume, eject } => return self.verify(task, drive, volume, *eject),
            Action::Play { cart, recipe } => return play::play(task, cart, recipe, &self.recipes, &self.places),
            Action::Flash { recipe, cart, hash, drive } => {
                task.say(&format!("Writing {} over {} ({})", cart.display(), drive.name, drive.device));
                // what's on it is gone once writing starts, even if that fails
                let before: Vec<String> = media::drives()?.into_iter().filter(|d| d.id == drive.id)
                    .flat_map(|d| d.volumes).map(|v| v.uuid).collect();
                let device = media::open_for_flash(drive)?;
                self.record(task, |c| c.erase(before.iter().map(String::as_str)));
                let hash = media::flash(cart, device, drive.size, hash.as_deref(), &mut |p| {
                    *lock(&task.progress) = Some(p);
                    !task.is_cancelled()
                })?;
                task.say("Written and checked");
                if let Some(uuid) = fs::File::open(cart).ok().and_then(|mut f| media::image_uuid(&mut f)) {
                    self.record(task, |c| c.add(&uuid, &drive.name, drive.size, vec![
                        Written { path: FLASHED.into(), recipe: Some(recipe), name: String::new(), hash, runtime: None },
                    ], &self.checksums));
                }
                format!("Flashed to {}. You can remove it now", drive.name)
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
        let (on_disc, others): (Vec<PathBuf>, Vec<PathBuf>) = missing.into_iter().partition(|m| self.dirs.disc_source(recipe, m).is_some());
        if !others.is_empty() && !has_library(&recipe.provider) {
            return Err(match recipe.provider.as_str() {
                "disc" => format!("Get these yourself: {}", list(&others)),
                store => format!("Get these from {} yourself: {}", store_title(store), list(&others)),
            });
        }
        if !on_disc.is_empty() {
            discs::read(recipe, &self.dirs, task)?;
        }
        if !others.is_empty() {
            self.stores.download(recipe, &self.dirs, task)?;
        }
        let missing = self.dirs.missing(recipe);
        if missing.is_empty() { Ok(()) } else { Err(format!("Still missing: {}", list(&missing))) }
    }

    fn make(&self, task: &Arc<Task>, recipe: &Recipe, answers: &[(String, String)]) -> Result<Made, String> {
        self.download(task, recipe)?;
        let owned = if recipe.personal { self.owned_dlc(task, recipe)? } else { Vec::new() };
        // what the builder leaves behind when it fails can be as large as the game
        let leftovers: Vec<PathBuf> = ["", "_staging", "_tmp", ".kzp"].iter()
            .map(|s| self.places.creator.join(format!("{}{}", recipe.id, s)))
            .filter(|p| !p.exists()).collect();
        let result = self.build(task, recipe, &owned, answers);
        if !matches!(&result, Ok(Made { doubt: None, .. })) && (recipe.extends.is_none() || recipe.personal) {
            leftovers.iter().filter(|p| !has_mounts(p)).for_each(|p| {
                let _ = if p.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) };
            });
        }
        result
    }

    /// The DLC to unlock: what's in the game's files and on the user's Steam account
    fn owned_dlc(&self, task: &Task, recipe: &Recipe) -> Result<Vec<(String, String)>, String> {
        task.say("Asking Steam which DLC you own");
        let owned = self.stores.owned_dlc(&recipe.steam_dlc)?;
        if owned.is_empty() {
            return Err("Your Steam account has none of the DLC this can unlock".into());
        }
        Ok(owned)
    }

    fn build(&self, task: &Arc<Task>, recipe: &Recipe, owned: &[(String, String)], answers: &[(String, String)]) -> Result<Made, String> {
        let outcome = self.places.creator.join(format!("{}.built", recipe.id));
        let _ = fs::remove_file(&outcome);
        let mut command = CommandBuilder::from_argv(self.builder.clone());
        command.args([recipe.full_id().as_ref(), outcome.as_os_str()]);
        if self.legacy {
            command.arg("--legacy");
        }
        if let Some(dir) = &self.places.output {
            command.args(["--output".as_ref(), dir.as_os_str()]);
        }
        if !owned.is_empty() {
            command.args(["--owned".to_string(), serde_json::to_string(owned).map_err(|e| e.to_string())?]);
        }
        // (not as arguments, which other users of the computer can see)
        answers.iter().for_each(|(name, answer)| command.env(name, answer));
        command.cwd(&self.places.creator);
        let result = task.run_command(command);
        let built = fs::read(&outcome).ok().and_then(|b| serde_json::from_slice::<Built>(&b).ok());
        let _ = fs::remove_file(&outcome);
        result?;
        let Built { mut file, hash, verified } = built.filter(|b| b.file.is_file()).ok_or("The builder didn't say what it built, see the log")?;
        match self.places.keep(&file) {
            Ok(kept) => file = kept,
            Err(e) => task.say(&format!("{e}. It stays in {}", self.places.creator.display())),
        }
        if let Err(e) = builds::record(&self.places.builds, recipe, &file, (!verified).then_some(&*hash)) {
            task.say(&format!("Can't remember that this file isn't verified: {e}"));
        }
        let doubt = (!verified && !recipe.is_own()).then(|| match recipe.hash {
            Some(_) => "its checksum differs from the recipe's, the files may be another version".into(),
            None => "the recipe has no checksum".into(),
        });
        Ok(Made { file, doubt })
    }

    fn verify(&self, task: &Task, drive: &Drive, volume: &str, eject: bool) -> Result<State, String> {
        let volume = volume_now(drive, volume)?;
        let checker = Checker { task, places: &self.places, recipes: &self.recipes, checksums: &self.checksums, builds: builds::Builds::load(&self.places.builds) };
        let mut root = None;
        let results = if volume.is_cart() {
            let mut device = media::open_for_read(drive, &volume)?;
            checker.flashed(&mut device, volume.size).map(|c| vec![c])
        } else {
            checker.files(root.insert(media::mount(&volume)?))
        };
        // a drive that was pulled out reads like a damaged one
        volume_now(drive, &volume.id)?;
        if let Ok(found) = &results && !volume.uuid.is_empty() {
            self.record(task, |c| {
                c.check(&volume.uuid, &volume_name(&volume, &drive.name), if volume.is_cart() { drive.size } else { volume.size }, found,
                    &self.recipes, &self.checksums, &checker.builds, |r| runtime_on(root.as_deref()?, r));
            });
        }
        if eject && let Err(e) = media::eject(drive) {
            task.say(&format!("The drive isn't safe to remove yet: {e}"));
        }
        verify::summary(&results?)
    }

    fn copy(&self, task: &Task, recipe: &Recipe, cart: &Path, hash: Option<&str>, runtime: Option<&Path>, drive: &Drive, volume: &str) -> Result<(), String> {
        let volume = &volume_now(drive, volume)?;
        let root = media::mount(volume)?;
        // the volume again, as its free space is only known once mounted
        let free = media::drives()?.iter().flat_map(|d| &d.volumes).find(|v| v.id == volume.id).and_then(|v| v.free);
        let (content, runtimes) = media::folders(&root);
        let mut files = vec![(cart, content, hash)];
        if let Some(r) = runtime {
            files.push((r, runtimes, None));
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
        let mut copied = Vec::new();
        for ((file, dir, hash), size) in files.iter().zip(&sizes) {
            task.say(&format!("Copying {} to {}", file.display(), dir.display()));
            copied.push(media::copy(file, dir, *hash, &mut |p| {
                *lock(&task.progress) = Some((before as f32 + p * *size as f32) / total.max(1) as f32);
                !task.is_cancelled()
            })?);
            before += size;
        }
        task.say("Copied and checked");
        if volume.uuid.is_empty() {
            task.say("This drive has no UUID to know it by, so what's on it isn't recorded");
            return Ok(());
        }
        let written = copied.into_iter().enumerate().map(|(i, (path, hash))| {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let runtime_id = name.strip_suffix(".kzr").unwrap_or(&name);
            Written {
                path: path.strip_prefix(&root).unwrap_or(&path).to_string_lossy().into_owned(),
                recipe: if i == 0 { Some(recipe) } else { self.recipes.iter().find(|r| r.is_runtime && r.id == runtime_id) },
                runtime: if i == 0 { runtime_on(&root, recipe) } else { None },
                name, hash,
            }
        }).collect();
        self.record(task, |c| {
            c.add(&volume.uuid, &volume_name(volume, &drive.name), volume.size, written, &self.checksums);
            // files may have been deleted from the drive since the last time
            if let Some(m) = c.media.get_mut(&volume.uuid) {
                m.files.retain(|path, _| root.join(path).is_file());
            }
        });
        Ok(())
    }

    fn burn(&self, task: &Task, recipe: &Recipe, files: &[burn::Item], disc: &Burner) -> Result<State, String> {
        task.say("Checking the files first");
        let hashes = burn::hashes(task, &files.iter().map(|f| (f.file.as_path(), f.hash.as_deref())).collect::<Vec<_>>())?;
        let paths: Vec<&Path> = files.iter().map(|f| f.file.as_path()).collect();
        let size: u64 = paths.iter().map(|p| fs::metadata(p).map_or(0, |m| m.len())).sum();
        if burn::space_for(size) > disc.kind.size && !disc.kind.may_be_larger {
            return Err(burn::too_large(size, disc.kind.size));
        }
        media::free_disc(disc)?;
        let (id, device) = (burn::DiscId::new(), disc.device.display().to_string());
        if !disc.blank && !disc.uuid.is_empty() {
            self.record(task, |c| c.erase([disc.uuid.as_str()].into_iter()));
        }
        *lock(&task.progress) = None;
        task.say(&format!("Burning to the {} in {}", disc.kind.name, disc.name));
        burn::write(task, &device, &paths, &burn::disc_label(&recipe.id), &id)?;
        task.say("Burned. Checking the disc");
        let checked = burn::check(task, &device, &paths.iter().copied().zip(hashes.iter().map(String::as_str)).collect::<Vec<_>>());
        // the system sees what's on it once it's put in again
        if let Err(e) = media::eject_disc(disc) {
            task.say(&format!("Can't eject the disc: {e}"));
        }
        let checked = checked?;
        let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let runtime = files.iter().find(|f| f.recipe.is_none()).map(|f| name(&f.file));
        let written = files.iter().zip(hashes).map(|(f, hash)| {
            let name = name(&f.file);
            let recipe = f.recipe.as_ref().or_else(|| self.recipes.iter().find(|r| r.is_runtime && Some(r.id.as_str()) == name.strip_suffix(".kzr")));
            Written { path: name.clone(), recipe, runtime: runtime.clone().filter(|_| f.recipe.is_some()), name, hash }
        }).collect();
        self.record(task, |c| c.add_disc(&id.uuid, disc.kind.name, disc.kind.size, written, &self.checksums));
        if checked {
            task.say("Burned and checked");
            Ok(State::Done(format!("Burned to a {}", disc.kind.name)))
        } else {
            Ok(State::Unverified(format!("Burned to a {}, but the check was cancelled", disc.kind.name)))
        }
    }

    /// Records what a drive holds. The drive is fine if that fails, so it's only said
    fn record(&self, task: &Task, change: impl FnOnce(&mut Collection)) {
        if let Err(e) = Collection::update(&self.places.collection, change) {
            task.say(&format!("Can't record what's on the drive: {e}"));
        }
    }
}

/// The file on a drive that has the runtime a recipe needs
fn runtime_on(root: &Path, recipe: &Recipe) -> Option<String> {
    let file = media::runtimes_on(root, recipe.runtime.as_ref()?).pop()?;
    Some(file.file_name()?.to_string_lossy().into_owned())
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

    /// A creator directory with a stand-in for the builder, and the files of some recipes. `made(file, hash,
    /// verified)` tells what it made
    fn creator(name: &str, script: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-{name}", std::process::id()));
        fs::create_dir_all(dir.join("files")).unwrap();
        fs::write(dir.join("builder"), format!("{MADE}{script}")).unwrap();
        files.iter().for_each(|f| fs::write(dir.join("files").join(f), "").unwrap());
        dir
    }

    fn places(dir: &Path) -> Places {
        Places { creator: dir.into(), content: dir.join("content"), runtimes: dir.join("runtimes"), builds: dir.join("builds.json"), collection: dir.join("media.json"), output: None }
    }

    fn run(dir: &Path, yaml: &str, make: usize) -> State {
        let recipes = Arc::new(crate::recipes::parse(yaml).unwrap());
        let files = dir.join("files");
        let dirs = SourceDirs { sources: dir.join("sources"), files: vec![files.clone()], steam: files.clone(), heroic: files, installers: None };
        let stores = Stores { config: dir.join("config"), cache: dir.join("cache"), steamcmd: dir.join("steamcmd") };
        let mut q = Queue::new(Context {
            places: places(dir), recipes: recipes.clone(), checksums: Arc::default(), dirs, stores, legacy: false,
            builder: vec!["python3".into(), dir.join("builder").into()],
        }, || {});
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
    const MADE: &str = "
import json, os, sys
id = sys.argv[1].split(':')[0]
def made(file, hash, verified):
    open(file, 'w').write('x')
    json.dump({'file': os.path.abspath(file), 'hash': hash, 'verified': verified}, open(sys.argv[2], 'w'))
";
    const GOOD: &str = "
if id == 'more' and not os.path.exists('content/game_aaaaa.kzp'): sys.exit('ERROR: no base')
hash = {'game': 'aaaaabbbbb', 'more': 'cccccddddd'}[id]
made(id + '_' + hash[:5] + '.kzp', hash, True)
";

    #[test]
    fn knows_whose_files_it_needs() {
        let db = crate::recipes::parse("
- {name: G, id: g, provider: gog, platform: linux}
- {name: D, id: d, provider: gog, platform: linux, extends: g}
- {name: O, id: o, provider: gog, platform: linux}
").unwrap();
        let needs = |action| {
            let job = Job { id: 1, title: String::new(), action, task: Arc::default(), state: Mutex::new(State::Queued) };
            db.iter().map(|r| job.needs_files_of(r, &db)).collect::<Vec<_>>()
        };
        assert_eq!(needs(Action::Make(db[1].clone())), [true, true, false]);
        assert_eq!(needs(Action::Download(db[1].clone())), [false, true, false]);
        assert_eq!(needs(Action::Make(db[0].clone())), [true, false, false]);
    }

    #[test]
    fn knows_which_runtime_it_uses() {
        let db = crate::recipes::parse("
- {name: G, id: g, provider: gog, platform: windows, runtime: windows}
- {name: D, id: d, provider: gog, platform: windows, extends: g}
- {name: O, id: o, provider: gog, platform: linux, runtime: none}
").unwrap();
        let uses = |recipe: usize, runtime: &str| {
            let action = Action::Play { cart: "x.kzp".into(), recipe: db[recipe].clone() };
            Job { id: 1, title: String::new(), action, task: Arc::default(), state: Mutex::new(State::Queued) }.uses(runtime, &db)
        };
        assert!(uses(0, "windows-3.0.kzr") && uses(1, "windows-3.0.kzr"));
        assert!(!uses(0, "xbox-1.0.kzr") && !uses(2, "windows-3.0.kzr"));
    }

    #[test]
    fn makes_the_base_game_first() {
        let dir = creator("base", GOOD, &["g.zip"]);
        assert!(matches!(run(&dir, DB, 1), State::Done(m) if m.ends_with("more_ccccc.kzp")));
        // both are kept in the content directory
        assert_eq!(fs::read_dir(dir.join("content")).unwrap().count(), 2);
        assert!(!dir.join("game_aaaaa.kzp").exists() && !dir.join("more_ccccc.kzp").exists() && !dir.join("more.built").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_different_hash_is_not_verified() {
        let bad = "os.mkdir(id + '_staging')\nmade(id + '_fffff.kzp', 'fffff00000000000', False)";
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
    fn asks_before_making() {
        let made = "assert os.environ['CD_KEY'] == 'ABC123'\nmade('key_12345.kzp', '1234500000000000', False)";
        let dir = creator("ask", made, &[]);
        let recipes = crate::recipes::parse("- {name: Key, id: key, provider: disc, platform: windows, ask: {CD_KEY: {question: 'Your key?', length: 6}}}").unwrap();
        let ctx = Context {
            places: places(&dir), recipes: Arc::new(recipes.clone()), checksums: Arc::default(), legacy: false,
            dirs: SourceDirs { sources: dir.clone(), files: vec![dir.clone()], steam: dir.clone(), heroic: dir.clone(), installers: None },
            stores: Stores { config: dir.join("config"), cache: dir.join("cache"), steamcmd: dir.join("steamcmd") },
            builder: vec!["python3".into(), dir.join("builder").into()],
        };
        let task = Arc::new(Task::default());
        let t = task.clone();
        let user = thread::spawn(move || {
            let wait = |text: &str| while !t.prompt().is_some_and(|p| p == text) { thread::sleep(Duration::from_millis(10)); };
            wait("Your key?");
            t.answer("abc-12");
            wait("It has 6 letters and digits without the dashes, not 5. Your key?");
            t.answer("abc-123");
        });
        // it differs between users, so there's nothing to verify
        assert!(matches!(ctx.run(&task, &Action::Make(recipes[0].clone())), Ok(State::Done(_))));
        user.join().unwrap();
        assert!(!lock(&task.term).lines().iter().any(|l| l.to_lowercase().contains("abc")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_recipe_without_a_hash_is_not_verified() {
        let made = "made('new_12345.kzp', '1234500000000000', False)";
        let dir = creator("nohash", made, &[]);
        let db = "- {name: New, id: new, provider: gog, platform: linux}";
        assert!(matches!(run(&dir, db, 0), State::Unverified(m) if m.contains("no checksum")));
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
