//! Makes carts and runtimes from recipes: collects the files in a directory, then packs it with
//! mkfs.erofs. A cart's hash depends on every byte and file mode made here, so the same steps have to
//! give the same files on every machine.
//!
//! This runs as a process of its own (`kazeta-creator __build`), started on a terminal by the UI and the
//! command line alike: its umask and current directory are the build's, programs can ask for passwords,
//! and stopping it cleans up.

mod edit;
pub mod emulator;
mod glob;
mod hfs;
mod msi;
pub mod root;
pub mod system;
pub mod tools;

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::Xxh3Default;

use crate::places::{Places, cache_dir};
use crate::recipes::{ICON, Recipe, Source, SourceDirs, base_game};
use crate::sources::part_of;
use system::{is_mount, remove, set_mode};

/// blizzard-tools, used for carts built from Blizzard CDs (StarCraft). Downloaded on first use; pinned
/// to a commit so carts stay reproducible
const BLIZZARD_COMMIT: &str = "75be9c9dd59ee2320bc6471c5afcaf3b5b2cffc7";
const BLIZZARD_XXH3: &str = "e0eb33888abd513c";

/// What was made
#[derive(Serialize, Deserialize)]
pub struct Built {
    pub file: PathBuf,
    pub hash: String,
    /// Whether it's the recipe's hash
    pub verified: bool,
}

// ---- programs

fn stop_if_interrupted() -> Result<(), String> {
    if system::interrupted() { Err("Cancelled".into()) } else { Ok(()) }
}

fn run(command: &mut Command) -> Result<ExitStatus, String> {
    stop_if_interrupted()?;
    let status = command.status().map_err(|e| format!("can't run {}: {e}", command.get_program().to_string_lossy()))?;
    stop_if_interrupted()?;
    Ok(status)
}

fn run_checked(command: &mut Command) -> Result<(), String> {
    let status = run(command)?;
    if status.success() { Ok(()) } else { Err(format!("{} failed ({status})", command.get_program().to_string_lossy())) }
}

/// Runs a program that can't ask anything
fn run_unattended(command: &mut Command) -> Result<ExitStatus, String> {
    run(command.stdin(Stdio::null()))
}

fn failed(path: &Path) -> impl Fn(std::io::Error) -> String {
    move |e| format!("{}: {e}", path.display())
}

/// The XXH3 of a file
pub fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(failed(path))?;
    let mut hash = Xxh3Default::new();
    let mut buf = vec![0; 4 << 20];
    loop {
        stop_if_interrupted()?;
        match file.read(&mut buf).map_err(failed(path))? {
            0 => return Ok(format!("{:016x}", hash.digest())),
            n => hash.update(&buf[..n]),
        }
    }
}

fn check_hash(path: &Path, expected: &str) -> Result<(), String> {
    let actual = hash_file(path)?;
    if actual == expected { Ok(()) } else {
        Err(format!("xxh3sum mismatch: {}\nExpect: {expected}\nActual: {actual}", path.file_name().unwrap_or_default().to_string_lossy()))
    }
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    use std::io::{IsTerminal, Write};
    println!("Downloading {url}");
    let shows = std::io::stdout().is_terminal();
    let result = crate::store::download(url, to, &system::interrupted, &mut |p| {
        if shows {
            print!("\r  {:.1}%", p * 100.0);
            let _ = std::io::stdout().flush();
        }
    });
    if shows {
        println!("\r{}", if result.is_ok() { "  100.0%" } else { "" });
    }
    result.map(drop).map_err(|e| if system::interrupted() { e } else { format!("Downloading {url}: {e}") })
}

/// The file of a source from the web, kept from the last time it was needed
fn web_file(source: &Source, dirs: &SourceDirs) -> Result<PathBuf, String> {
    let uri = source.uri.as_deref().unwrap_or_default();
    let path = dirs.web_file(source).ok_or_else(|| format!("not the address of a file: {uri}"))?;
    if path.is_file() {
        match &source.xxh3sum {
            Some(hash) if hash_file(&path)? != *hash => println!("{} is damaged, downloading it again", path.display()),
            _ => return Ok(path),
        }
    }
    fs::create_dir_all(path.parent().unwrap_or(&path)).map_err(failed(&path))?;
    let part = part_of(&path);
    let result = download(uri, &part)
        .and_then(|_| source.xxh3sum.as_ref().map_or(Ok(()), |hash| check_hash(&part, hash)))
        .and_then(|_| fs::rename(&part, &path).map_err(failed(&path)));
    if let Err(e) = result {
        let _ = fs::remove_file(&part);
        let _ = fs::remove_dir(path.parent().unwrap_or(&path));
        return Err(e);
    }
    Ok(path)
}

/// The `blizzard` tool
fn blizzard() -> Result<PathBuf, String> {
    let path = cache_dir().join("blizzard-tools").join(BLIZZARD_COMMIT).join("blizzard");
    if !path.is_file() {
        println!("Downloading blizzard-tools {}", &BLIZZARD_COMMIT[..7]);
        let part = path.with_extension("part");
        fs::create_dir_all(path.parent().unwrap_or(&path)).map_err(failed(&path))?;
        download(&format!("https://raw.githubusercontent.com/kazetaos/blizzard-tools/{BLIZZARD_COMMIT}/blizzard"), &part)?;
        check_hash(&part, BLIZZARD_XXH3)?;
        system::make_executable(&part).and_then(|_| fs::rename(&part, &path)).map_err(failed(&path))?;
    }
    Ok(path)
}

// ---- the build

/// The directories and files a build makes, all in kazeta-creator's directory (the current one)
struct Work {
    /// The cart's files
    cart: PathBuf,
    /// Where a source is unpacked
    staging: PathBuf,
    /// mkfs.erofs buffers data here; /tmp may be too small for large games
    tmp: PathBuf,
    /// DLC is built on top of its base game, the same way Kazeta mounts it: the base cart is mounted here
    /// and below the cart directory with the kernel's overlayfs, so sources, `ini`, `patches` and `post`
    /// see the game's files, and only what they add or change goes in the DLC cart (`layer`), as
    /// overlayfs writes it. Mounting needs root
    base: PathBuf,
    overlay_work: PathBuf,
    layer: PathBuf,
    root: root::Root,
}

impl Work {
    fn new(id: &str, is_dlc: bool) -> Work {
        let dir = |suffix: &str| PathBuf::from(format!("{id}{suffix}"));
        Work {
            cart: dir(""), staging: dir("_staging"), tmp: dir("_tmp"),
            base: dir("_base"), overlay_work: dir("_work"), layer: if is_dlc { dir("_layer") } else { dir("") },
            root: root::Root::new(id),
        }
    }

    fn unmount(&self) {
        if is_mount(&self.cart) || is_mount(&self.base) {
            // (also after an interruption)
            let _ = self.root.detach();
        }
    }

    /// Makes empty directories, removing what an earlier build left
    fn prepare(&self, id: &str) -> Result<(), String> {
        // a build that was killed may have left them mounted, and removing would delete through them;
        // overlayfs' work directory and whiteouts belong to root
        self.unmount();
        if is_mount(&self.cart) || is_mount(&self.base) {
            return Err(format!("{} is still mounted", self.cart.display()));
        }
        let layer = PathBuf::from(format!("{id}_layer"));
        let left = [&self.base, &self.overlay_work, &layer];
        if left.iter().any(|d| fs::symlink_metadata(d).is_ok()) {
            self.root.remove()?;
        }
        empty(&self.cart)?;
        empty(&self.tmp)
    }

    fn mount(&self, base_cart: &Path) -> Result<(), String> {
        for dir in [&self.base, &self.overlay_work, &self.layer] {
            fs::create_dir(dir).map_err(failed(dir))?;
        }
        println!("Mounting the base game {} (needs root)", base_cart.display());
        stop_if_interrupted()?;
        self.root.mount(base_cart)?;
        stop_if_interrupted()
    }

    /// Unmounts the DLC and checks its files. It only adds and changes the game's files (a changed file is
    /// stored whole): it doesn't delete them (whiteouts), and can't replace a directory, as overlayfs
    /// marks the new one opaque with an extended attribute, and carts have none (`-x -1`)
    fn finish_layer(&self) -> Result<(), String> {
        stop_if_interrupted()?;
        self.root.unmount()?;
        self.root.check()
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.unmount();
    }
}

fn empty(dir: &Path) -> Result<(), String> {
    remove(dir).and_then(|_| fs::create_dir(dir)).map_err(failed(dir))
}

/// Whether an id has only the characters allowed in one, and `extra`
pub fn is_safe_id(id: &str, extra: &str) -> bool {
    !id.is_empty() && !id.starts_with('.') && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || extra.contains(c))
}

/// Makes a recipe's cart or runtime in kazeta-creator's directory. `legacy` makes the image as was done
/// before d300ea5 ("Make cart builds reproducible across machines"): with extended attributes and the
/// builder's uid and gid. Its hash is then the one recorded before that change, which shows the content
/// didn't change before the hash is updated. `owned`: the DLC (id, name) that `personal` DLC unlocks
pub fn build(recipe: &Recipe, recipes: &[Recipe], places: &Places, dirs: &SourceDirs, legacy: bool, owned: &[(String, String)]) -> Result<Built, String> {
    if system::is_root() {
        return Err("don't run kazeta-creator as root: packages built as root get different file modes and checksums".into());
    }
    let id = &recipe.id;
    // Kazeta names a game's save data directory by its Id, and only accepts these. Runtimes' ids are only
    // their file name (`windows-2.0.kzr`)
    if !is_safe_id(id, if recipe.is_runtime { "._" } else { "" }) {
        return Err(format!("id '{id}' may only have lower case letters, digits and -"));
    }
    if let Some((name, _)) = recipe.ask.iter().find(|(name, _)| std::env::var_os(name).is_none()) {
        return Err(format!("no answer for {name}"));
    }
    if recipe.lacks_exec() {
        return Err("the recipe has no `exec`".into());
    }
    system::set_umask();
    std::env::set_current_dir(&places.creator).map_err(failed(&places.creator))?;

    let base = match &recipe.extends {
        Some(_) if recipe.is_runtime => return Err("runtimes can't extend a game".into()),
        Some(extends) => {
            let base = base_game(recipe, recipes).ok_or_else(|| format!("extends: '{extends}' must match one game, add the provider and/or platform, e.g. game-name:steam:linux"))?;
            let hash = base.hash.as_deref()
                .ok_or_else(|| format!("the base game {} has no xxh3sum; confirm its package works and record its checksum first", base.id))?;
            if recipe.personal {
                // only the game's list of DLC changes, which is known without its cart
                Some((base, hash, None))
            } else {
                let cart = places.made(base).ok_or_else(|| format!("base game package not found: {}; build it first: kazeta-creator build {}",
                    base.output_name().unwrap_or_default(), base.full_id()))?;
                println!("Checking base game package {}", cart.display());
                check_hash(&cart, hash)?;
                Some((base, hash, Some(cart)))
            }
        }
        None => None,
    };

    tools::check(recipe)?;

    let base_cart = base.as_ref().and_then(|b| b.2.as_ref());
    let work = Work::new(id, base_cart.is_some());
    work.prepare(id)?;
    if let Some(cart) = base_cart {
        work.mount(cart)?;
    }
    let mut env = recipe.env.clone();
    let mut blizzard_media = Vec::new();
    for source in &recipe.sources {
        add_source(recipe, source, dirs, &work, &mut env, &mut blizzard_media)?;
    }
    remove(&work.staging).map_err(failed(&work.staging))?;

    emulator::lock_dlc(recipe, &work.cart)?;
    emulator::name_user(recipe, &work.cart)?;
    if let Some((game, _, _)) = &base {
        let own: Vec<(String, String)> = recipe.steam_dlc.iter().map(|id| (id.clone(), recipe.name.clone())).collect();
        let dlc = if recipe.personal { owned } else { &own };
        if !dlc.is_empty() {
            emulator::unlock_dlc(game, &work.cart, dlc)?;
        }
    }

    if !recipe.is_runtime {
        // DLC only has an icon of its own if it added one, not the base game's
        let has_icon = work.layer.join(ICON).exists();
        // DLC without `exec` isn't shown on its own, as it is played with its base game
        if !has_icon && (base.is_none() || recipe.exec.is_some()) {
            println!("WARNING: no icon found");
        }
        let info = cart_info(recipe, base.as_ref().map(|b| (b.0.id.as_str(), b.1)), has_icon, &env)?;
        write(&work.cart.join("org.kazeta.cart.kzi"), &info)?;
    }
    if let Some(app) = &recipe.steam_app_id {
        write(&work.cart.join("steam_appid.txt"), app)?;
    }
    for (name, settings) in recipe.ini.iter() {
        edit::set_ini(&file_in(&work.cart, "ini", name)?, settings)?;
    }
    for (name, patches) in recipe.patches.iter() {
        edit::patch(&file_in(&work.cart, "patches", name)?, name, patches)?;
    }
    for script in &recipe.post {
        run_post(script, &work)?;
    }
    if base_cart.is_some() {
        work.finish_layer()?;
    }

    // Windows carts default to 1980-01-01, the DOS/FAT epoch: Windows programs don't expect files
    // from 1970 (Unity's Mono refuses to load assemblies with a zero mtime); other carts to 0.
    // DLC goes with its base game's files, and so its runtime
    let runtime = base.as_ref().map_or(recipe, |b| b.0).runtime.as_deref();
    let on_windows = !recipe.is_runtime && runtime.is_some_and(|r| r.starts_with("windows"));
    let timestamp = recipe.timestamp.as_deref().unwrap_or(if on_windows { "315532800" } else { "0" });
    let image = PathBuf::from(format!("{id}.{}", if recipe.is_runtime { "kzr" } else { "kzp" }));
    remove(&image).map_err(failed(&image))?;
    make_image(recipe, timestamp, &work, &image, legacy)?;
    if base_cart.is_some() {
        // overlayfs' work directory belongs to root
        work.root.remove()?;
    }
    for dir in [&work.tmp, &work.cart] {
        remove(dir).map_err(failed(dir))?;
    }

    let hash = hash_file(&image)?;
    let verified = recipe.hash.as_ref() == Some(&hash);
    match &recipe.hash {
        Some(_) if verified => println!("OK: xxh3sum matches: {hash}"),
        Some(expected) => println!("WARNING: xxh3sum mismatch: {}\nExpect: {expected}\nActual: {hash}", image.display()),
        None if recipe.personal => println!("Unlocks {}", owned.iter().map(|d| d.1.as_str()).collect::<Vec<_>>().join(", ")),
        None if recipe.is_own() => {}
        None => println!("WARNING: recipe has no xxh3sum; build not verified: {hash}"),
    }
    // carts name their runtime, so runtimes keep their plain name
    let name = if recipe.is_runtime { image.clone() } else { PathBuf::from(format!("{id}_{}.kzp", &hash[..5])) };
    fs::rename(&image, &name).map_err(failed(&name))?;
    Ok(Built { file: places.creator.join(name), hash, verified })
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(failed(path))
}

fn file_in(cart: &Path, key: &str, name: &str) -> Result<PathBuf, String> {
    Some(cart.join(name)).filter(|p| p.is_file()).ok_or_else(|| format!("{key}: {name} not found"))
}

/// Joins as text: a path ending with / keeps it, which tells mv that it's a directory
fn destination(cart: &Path, name: &str) -> String {
    format!("{}/{}", cart.display(), name.trim_start_matches('/'))
}

fn add_source(recipe: &Recipe, source: &Source, dirs: &SourceDirs, work: &Work, env: &mut crate::recipes::Pairs<String>,
              blizzard_media: &mut Vec<PathBuf>) -> Result<(), String> {
    // a file written from the recipe itself (launch scripts, configs), instead of `post` heredocs
    if source.kind.as_deref() == Some("inline") {
        let (Some(content), Some(name)) = (&source.content, source.destination.as_deref().filter(|d| !d.ends_with('/'))) else {
            return Err("'inline' sources need 'content' and a file 'destination'".into());
        };
        let path = work.cart.join(name);
        fs::create_dir_all(path.parent().unwrap_or(&work.cart)).map_err(failed(&path))?;
        write(&path, content)?;
        return set_mode(&path, if source.executable { 0o755 } else { 0o644 }).map_err(failed(&path));
    }
    let uri = source.uri.as_deref().ok_or("missing `uri` key in source")?;
    empty(&work.staging)?;
    let name = uri.rsplit('/').next().unwrap_or_default();
    let path = if let Some(inside) = uri.strip_prefix("cart://") {
        work.cart.join(inside)
    } else if uri.starts_with("https://") || uri.starts_with("http://") {
        web_file(source, dirs)?
    } else {
        dirs.path(recipe, source).ok_or_else(|| format!("unknown URI: {uri}"))?
    };
    if !path.exists() {
        return Err(format!("File or directory not found: {}", path.display()));
    }
    if let Some(expected) = source.xxh3sum.as_ref().filter(|_| path.is_file() && !uri.starts_with("http")) {
        check_hash(&path, expected)?;
    }
    if source.process == Some(false) {
        return Ok(());
    }

    let staging = &work.staging;
    let shown = path.to_string_lossy();
    let ends = |e: &str| shown.ends_with(e);
    let kind = tools::kind(source, &shown, path.is_dir());
    // the unpackers' statuses are ignored: some end with a warning for files that are fine (unzip with
    // the script in front of GOG's archives). What's missing shows in the cart's hash
    match kind {
        "tar" => { run_unattended(Command::new("tar").arg("-xf").arg(&path).arg("-C").arg(staging))?; }
        "zip" => { run_unattended(Command::new("unzip").arg("-q").arg(&path).arg("-d").arg(staging))?; }
        "7z" => {
            let mut out = OsString::from("-o");
            out.push(staging);
            run_unattended(Command::new("7z").args(["x", "-y", "-bso0", "-bsp0"]).arg(out).arg(&path))?;
        }
        "hfs" => hfs::extract(&path, staging)?,
        "inno" => { run(Command::new("innoextract").args(["--silent", "--progress=1"]).arg(&path).arg("-d").arg(staging))?; }
        "msi" => {
            // installed into the prefix and the cart's registry; `include` names the MSI in a directory
            // source (steam://), destination doesn't apply
            let include = source.include.as_ref().and_then(|i| i.first());
            let msi = include.filter(|_| path.is_dir()).map_or(path.clone(), |i| path.join(i));
            return msi::install(&msi, source, &work.cart, staging, env);
        }
        "icon" => {
            let (Some(layer), Some(name)) = (source.include.as_ref().and_then(|i| i.first()), &source.destination) else {
                return Err("Provide 'include' and 'destination' fields for 'icon' type sources or set type to 'plain'".into());
            };
            let mut from = path.into_os_string();
            from.push(format!("[{layer}]"));
            return run_checked(Command::new("magick").arg(from).arg("-strip").arg(work.cart.join(name)));
        }
        "dir" => {
            for files in glob::glob(&path, "*").chunks(200) {
                run_unattended(Command::new("cp").arg("-r").arg("--").args(files).arg(staging))?;
            }
        }
        "plain" => {
            run_unattended(Command::new("cp").arg("--").arg(&path).arg(staging))?;
            if source.executable || (ends(".AppImage") && uri.starts_with("http")) {
                let copy = staging.join(path.file_name().unwrap_or_default());
                system::make_executable(&copy).map_err(failed(&copy))?;
            }
        }
        // these work on the files already in the cart (or in `destination`), like Blizzard's installers:
        // Brood War installs over StarCraft, patches patch it
        "blizzard-install" | "bnupdate" => {
            let mut command = Command::new(blizzard()?);
            command.arg(if kind == "bnupdate" { "patch" } else { "install" }).arg(&path)
                .arg(destination(&work.cart, source.destination.as_deref().unwrap_or_default()));
            if kind == "bnupdate" {
                // Warcraft III's patches diff against files its installer only keeps as backups
                blizzard_media.iter().for_each(|m| { command.arg("--cd").arg(m); });
            } else {
                blizzard_media.push(path);
            }
            return run_checked(&mut command);
        }
        _ => return Err(format!("Unknown file type for file: \"{name}\"\nFile type must be one of: 'tar', 'zip', '7z', 'inno', 'hfs', \
            'msi', 'icon', 'dir', 'plain', 'inline', 'blizzard-install', 'bnupdate'")),
    }

    for file in source.exclude.iter().flat_map(|e| glob::glob(staging, e)) {
        remove(&file).map_err(failed(&file))?;
    }
    let everything = ["*".to_string()];
    let to = match &source.destination {
        Some(name) => destination(&work.cart, name),
        None => work.cart.display().to_string(),
    };
    let to_dir = to.rsplit_once('/').map(|t| t.0);
    for file in source.include.as_deref().unwrap_or(&everything).iter().flat_map(|i| glob::glob(staging, i)) {
        if let Some(dir) = to_dir {
            fs::create_dir_all(dir).map_err(failed(Path::new(dir)))?;
        }
        run_unattended(Command::new("mv").arg("--").arg(&file).arg(&to))?;
    }
    Ok(())
}

/// The cart's description for Kazeta. `base`: the id and hash of the game a DLC extends
fn cart_info(recipe: &Recipe, base: Option<(&str, &str)>, has_icon: bool, env: &crate::recipes::Pairs<String>) -> Result<String, String> {
    let mut lines = vec![format!("Name={}", recipe.name)];
    match base {
        None => {
            lines.push(format!("Id={}", recipe.id));
            lines.push(format!("Exec={}", recipe.exec.as_deref().ok_or("the recipe has no `exec`")?));
            lines.push(format!("Icon={ICON}"));
        }
        Some((id, hash)) => {
            // Kazeta finds the base game by its id; the hash is only an annotation
            lines.push(format!("Extends={id}:{hash}"));
            // DLC with an Id gets save data of its own, otherwise it uses the base game's
            if recipe.own_saves {
                lines.push(format!("Id={}", recipe.id));
            }
            // DLC with an Exec is a game of its own, offered next to the base game
            lines.extend(recipe.exec.iter().map(|e| format!("Exec={e}")));
            if has_icon {
                lines.push(format!("Icon={ICON}"));
            }
        }
    }
    lines.extend(recipe.path.iter().map(|p| format!("Path={p}")));
    lines.extend(recipe.gamescope.iter().map(|g| format!("GamescopeOptions={g}")));
    // Kazeta merges gamescope options with those below (the display resolution, the base game);
    // this drops them instead
    if recipe.gamescope_replace {
        lines.push("ReplaceGamescopeOptions=true".into());
    }
    lines.extend(recipe.runtime.iter().map(|r| format!("Runtime={r}")));
    // one Env line per variable, set by the runtime for the game (Linux) or Proton (Windows)
    for (name, value) in env.iter() {
        if name.contains('=') || value.contains('\n') {
            return Err(format!("env {name}: names can't contain '=', values can't contain newlines"));
        }
        lines.push(format!("Env={name}={value}"));
    }
    Ok(lines.join("\n") + "\n")
}

fn run_post(script: &str, work: &Work) -> Result<(), String> {
    let file = std::path::absolute(work.tmp.join("post")).map_err(|e| e.to_string())?;
    write(&file, &format!("#! /bin/bash\n{script}"))?;
    let mut command = Command::new("bash");
    // the C locale, so sorting, globs, case conversion, dates and messages don't depend on the
    // builder's language (sort orders words differently in en_US and C, and so on)
    command.arg(&file).current_dir(&work.cart).env("LC_ALL", "C");
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    if script.split(|c| !is_word(c)).any(|w| w == "blizzard") {
        // the tool is available to post scripts as `blizzard`
        let tool = blizzard()?;
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = tool.parent().map(Path::to_path_buf).into_iter().chain(std::env::split_paths(&path));
        command.env("PATH", std::env::join_paths(path).map_err(|e| e.to_string())?);
    }
    let status = run(&mut command)?;
    if !status.success() {
        println!("WARNING: the recipe's script ended with {status}");
    }
    Ok(())
}

/// The UUID of the images made for a recipe id
pub fn image_uuid(id: &str) -> String {
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, format!("org.kazeta.{id}").as_bytes()).to_string()
}

fn make_image(recipe: &Recipe, timestamp: &str, work: &Work, image: &Path, legacy: bool) -> Result<(), String> {
    let mut command = Command::new("mkfs.erofs");
    command.args(["-T", timestamp, "-U", &image_uuid(&recipe.id), "-zlz4"]);
    if !legacy {
        // no extended attributes: they'd carry the build machine's (SELinux labels, ...) into the image.
        // Files belong to Kazeta's user (uid and gid 1000, whoever builds the cart): Kazeta's overlayfs
        // keeps the owners, and Wine (its prefix is in the runtime) and games writing next to their
        // files need it
        command.args(["-x", "-1", "--force-uid=1000", "--force-gid=1000"]);
    }
    // runtimes repeat a lot of data (Proton ships many DLLs several times); dedupe stores it once
    // (needs Linux 6.1+). Not for carts, as it would change their hashes
    if recipe.is_runtime {
        command.arg("-Ededupe");
    }
    let tmp = std::path::absolute(&work.tmp).map_err(|e| e.to_string())?;
    run_checked(command.arg(image).arg(&work.layer).env("TMPDIR", tmp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_carts() {
        let db = crate::recipes::parse("
- {name: G, id: g, exec: '\"G.exe\"', path: d, runtime: windows, gamescope: -F, env: {B: '1', A: x}}
- {name: D, id: d, extends: g, own_saves: true, gamescope_replace: true}
- {name: N, id: n}
").unwrap();
        assert_eq!(cart_info(&db[0], None, false, &db[0].env).unwrap(),
            "Name=G\nId=g\nExec=\"G.exe\"\nIcon=org.kazeta.icon.png\nPath=d\nGamescopeOptions=-F\nRuntime=windows\nEnv=B=1\nEnv=A=x\n");
        assert_eq!(cart_info(&db[1], Some(("g", "ab")), false, &db[1].env).unwrap(), "Name=D\nExtends=g:ab\nId=d\nReplaceGamescopeOptions=true\n");
        assert!(cart_info(&db[2], None, false, &db[2].env).is_err());
    }

    #[test]
    fn keeps_web_files() {
        use crate::store::tests::serve;
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-web", std::process::id()));
        let dirs = SourceDirs { sources: dir.clone(), files: vec![dir.clone()], steam: dir.clone(), heroic: dir.clone(), installers: None };
        let answer = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
        let hash = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(b"hello"));
        for hash in [Some(hash), None] {
            // (each server answers once)
            let source = Source { uri: Some(serve(answer)), xxh3sum: hash.clone(), ..Default::default() };
            let file = web_file(&source, &dirs).unwrap();
            assert_eq!(web_file(&source, &dirs).unwrap(), file);
            assert_eq!(fs::read(&file).unwrap(), b"hello");
            if hash.is_some() {
                fs::write(&file, "hellO").unwrap();
                let again = Source { uri: Some(serve(answer)), ..source };
                assert_eq!(web_file(&again, &dirs).unwrap(), file);
                assert_eq!(fs::read(&file).unwrap(), b"hello");
            }
        }
        let other = Source { uri: Some(serve(answer)), xxh3sum: Some("0123".into()), ..Default::default() };
        assert!(web_file(&other, &dirs).unwrap_err().contains("mismatch"));
        assert_eq!(fs::read_dir(dir.join("web")).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn image_uuids() {
        // Python's uuid.uuid5(uuid.NAMESPACE_DNS, 'org.kazeta.none')
        assert_eq!(image_uuid("none"), "d168aa42-cd18-5cb2-8a7f-65ae96bc3359");
    }
}
