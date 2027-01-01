//! The command line: making carts, and the stores' libraries and downloads, without the window.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde_json::json;

use crate::build::{self, system};
use crate::builds::Builds;
use crate::catalog::{STORES, has_library, norm, store_title};
use crate::checksums::Checksums;
use crate::collection::{Collection, FLASHED, Outcome, Standing, date};
use crate::command::{Task, find_creator_dir};
use crate::contents::{self, Kind};
use crate::host::VERSION;
use crate::jobs::{Action, BUILD, Context, State, builder};
use crate::local;
use crate::places::{Places, config_dir, data_dir};
use crate::recipes::{self, Recipe, SourceDirs};
use crate::sources::DISC;
use crate::store::{Status, Stores, sign_in_help};

const HELP: &str = "\
Builds Kazeta packages from the recipes in contentdb.yaml.

Usage: kazeta-creator [command]

  (none)                        Open the window
  build <id>...                 Build packages, downloading their files if needed. `build` can be left out
      -o, --output DIR            Put them in DIR instead of ~/.local/share/kazeta/content (runtimes:
                                  ~/.local/share/kazeta/runtimes)
      --dlc                       Build the package that unlocks the DLC you own of these games, for DLC that is
                                  in the game's own files. It goes on the same drive as the game's package
      --legacy                    Build the image as before packages were reproducible, to check old checksums
  recipes                       List the recipes, with their ids
  download <id>...              Only download the files, or read them from their disc
      --dir DIR                   Put installers in DIR (not games of Steam, Epic and Amazon)
  library [store...]            List the games you own
      --new                       Only those without a recipe
      --json
  files <id or file>            List the files in a package that was built, or in any package, runtime,
                                installer or archive, with their sizes
  media [--json]                List the packages on your SD cards and other drives, as far as known
  login <store> [answer]        Sign in to a store: gog, itch, epic, amazon, or steam with your user name
  status [--json]               Show which stores you're signed in to

An id can have the store and platform added when several recipes share it: celeste:itch:linux

Downloaded files are kept in ~/.local/share/kazeta-creator/sources. Files in ~/Downloads and games installed by
Steam and Heroic are used too, but not changed. ~/.config/kazeta-creator/settings.yaml can set other
directories: sources_dir, steam_dir and heroic_dir, and files_dirs, a list of places to look in besides ~/Downloads.
";

const NOT_FOUND: &str = "contentdb.yaml wasn't found. Start this program from a copy of the kazeta-creator repository, or set \
    KAZETA_CREATOR_DIR to its path";

/// Runs a command, returns the exit status
pub fn run(args: &[String]) -> i32 {
    let (command, rest) = (args[0].as_str(), &args[1..]);
    let result = match command {
        BUILD => build_one(rest),
        build::root::ROOT => match rest {
            [dir, id] => build::root::serve(Path::new(dir), id).map(|_| true),
            _ => Err(usage()),
        },
        "help" | "-h" | "--help" => {
            print!("{HELP}");
            Ok(true)
        }
        "-V" | "--version" => {
            println!("kazeta-creator {VERSION}");
            Ok(true)
        }
        // (`make` is its earlier name)
        "build" | "make" => make(rest),
        "recipes" => list_recipes(rest),
        "download" => download(rest),
        "library" => library(rest),
        "files" => files(rest),
        "media" => media(rest),
        "login" => login(rest),
        "status" => status(rest),
        _ => make(args),
    };
    match result {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            eprintln!("ERROR: {e}");
            if system::interrupted() { 130 } else { 1 }
        }
    }
}

fn usage() -> String {
    "that isn't how this is used, see kazeta-creator --help".into()
}

/// Command line arguments: which flags were given, the values of options, and the rest
struct Args {
    flags: Vec<String>,
    values: BTreeMap<String, String>,
    rest: Vec<String>,
}

fn parse(args: &[String], flags: &[&str], options: &[&str]) -> Result<Args, String> {
    let mut out = Args { flags: Vec::new(), values: BTreeMap::new(), rest: Vec::new() };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, value) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (arg.as_str(), None),
        };
        if options.contains(&name) {
            let value = value.or_else(|| args.next().cloned()).ok_or_else(|| format!("{name} needs a value"))?;
            out.values.insert(name.into(), value);
        } else if flags.contains(&arg.as_str()) {
            out.flags.push(arg.clone());
        } else if arg.starts_with('-') {
            return Err(format!("unknown option {arg}, see kazeta-creator --help"));
        } else {
            out.rest.push(arg.clone());
        }
    }
    Ok(out)
}

fn creator_dir() -> Result<PathBuf, String> {
    find_creator_dir().ok_or_else(|| NOT_FOUND.into())
}

/// (the builder this starts loads the same ones, without looking for newer ones)
fn latest_recipes(creator: &Path) -> Result<Vec<Recipe>, String> {
    if let Err(e) = recipes::update(creator) {
        eprintln!("WARNING: {e}");
    }
    load_recipes(creator)
}

fn load_recipes(creator: &Path) -> Result<Vec<Recipe>, String> {
    let loaded = recipes::load(creator, &local::dir())?;
    loaded.problems.iter().for_each(|p| eprintln!("WARNING: {p}"));
    Ok(loaded.recipes)
}

/// The recipe an id stands for, `id[:store[:platform[:local]]]`. `any`: which of several to choose if it's only one
fn find<'a>(id: &str, recipes: &'a [Recipe], prefer: impl Fn(&Recipe) -> bool) -> Result<&'a Recipe, String> {
    // (without `:local`, a full id is also the start of the one of the user's own recipe)
    if let Some(recipe) = recipes.iter().find(|r| r.full_id() == id) {
        return Ok(recipe);
    }
    let parts: Vec<&str> = id.split(':').collect();
    let mut found: Vec<&Recipe> = recipes.iter()
        .filter(|r| r.id == parts[0] && parts.get(1).is_none_or(|p| r.provider == *p) && parts.get(2).is_none_or(|p| r.platform == *p) && parts.len() <= 3)
        .collect();
    if found.len() > 1 && found.iter().any(|r| prefer(r)) {
        found.retain(|r| prefer(r));
    }
    match found[..] {
        [recipe] => Ok(recipe),
        [] => Err(format!("'{id}' not found: `kazeta-creator recipes` lists the ids, `--help` the commands")),
        _ => Err(format!("'{id}' is several recipes, add the store and platform: {}", found.iter().map(|r| r.full_id()).collect::<Vec<_>>().join(", "))),
    }
}

/// The DLC made for a game that unlocks what's owned
fn personal_dlc<'a>(game: &Recipe, recipes: &'a [Recipe]) -> Result<&'a Recipe, String> {
    recipes.iter().find(|r| r.personal && r.extends.as_deref() == Some(&game.full_id()))
        .ok_or_else(|| format!("{} has no DLC to unlock: its recipe has no steam_dlc", game.name))
}

fn context(output: Option<PathBuf>, legacy: bool) -> Result<Context, String> {
    let creator = creator_dir()?;
    Ok(Context {
        recipes: Arc::new(latest_recipes(&creator)?),
        checksums: Arc::new(Checksums::load(&creator)),
        dirs: SourceDirs::load(&config_dir(), &data_dir())?,
        stores: Stores::new(),
        places: Places { output, ..Places::new(creator) },
        builder: builder()?,
        legacy,
    })
}

fn absolute(path: Option<&String>) -> Result<Option<PathBuf>, String> {
    path.map(|p| std::path::absolute(p).map_err(|e| format!("{p}: {e}"))).transpose()
}

fn make(args: &[String]) -> Result<bool, String> {
    let args = parse(args, &["--legacy", "--dlc"], &["-o", "--output"])?;
    let has = |f: &str| args.flags.iter().any(|g| g == f);
    if system::is_root() {
        return Err("don't run kazeta-creator as root: packages built as root get different file modes and checksums".into());
    }
    let ctx = context(absolute(args.values.get("-o").or(args.values.get("--output")))?, has("--legacy"))?;
    let chosen = args.rest.iter().map(|id| {
        let recipe = find(id, &ctx.recipes, |_| false)?;
        if has("--dlc") { personal_dlc(recipe, &ctx.recipes) } else { Ok(recipe) }
    }).collect::<Result<Vec<_>, String>>()?;
    if chosen.is_empty() {
        return Err(usage());
    }
    // a cart that differs from its recipe's fails; one whose recipe has no hash yet is as expected
    run_all(&ctx, chosen, Action::Make, |r| r.hash.is_none())
}

fn download(args: &[String]) -> Result<bool, String> {
    let args = parse(args, &[], &["--dir"])?;
    let mut ctx = context(None, false)?;
    ctx.dirs.installers = absolute(args.values.get("--dir"))?;
    let chosen = args.rest.iter().map(|id| find(id, &ctx.recipes, |r| has_library(&r.provider) || r.provider == DISC)).collect::<Result<Vec<_>, _>>()?;
    if chosen.is_empty() {
        return Err(usage());
    }
    run_all(&ctx, chosen, Action::Download, |_| true)
}

fn run_all(ctx: &Context, recipes: Vec<&Recipe>, action: fn(Recipe) -> Action, unverified_is_fine: impl Fn(&Recipe) -> bool) -> Result<bool, String> {
    system::catch_interrupts();
    let mut ok = true;
    for recipe in recipes {
        let task = Task::on_console();
        let result = ctx.run(&task, &action(recipe.clone()));
        let id = recipe.full_id();
        ok &= match result {
            Ok(State::Unverified(m)) => {
                task.say(&format!("{id}: {m}"));
                unverified_is_fine(recipe)
            }
            Ok(State::Done(m)) => {
                task.say(&format!("{id}: {m}"));
                true
            }
            Ok(_) => true,
            Err(e) if task.is_cancelled() => return Err(e),
            Err(e) => {
                eprintln!("ERROR: {id}: {e}");
                false
            }
        };
    }
    Ok(ok)
}

/// `__build <id> <file for the outcome>`, run by `Context::build`
fn build_one(args: &[String]) -> Result<bool, String> {
    let args = parse(args, &["--legacy"], &["--output", "--owned"])?;
    let [id, outcome] = &args.rest[..] else { return Err(usage()) };
    system::catch_interrupts();
    let creator = std::env::current_dir().map_err(|e| e.to_string())?;
    let recipes = load_recipes(&creator)?;
    let dirs = SourceDirs::load(&config_dir(), &data_dir())?;
    let places = Places { output: absolute(args.values.get("--output"))?, ..Places::new(creator) };
    let owned: Vec<(String, String)> = args.values.get("--owned").map_or(Ok(Vec::new()), |o| serde_json::from_str(o)).map_err(|e| e.to_string())?;
    let built = build::build(find(id, &recipes, |_| false)?, &recipes, &places, &dirs, !args.flags.is_empty(), &owned)?;
    std::fs::write(outcome, serde_json::to_vec(&built).map_err(|e| e.to_string())?).map_err(|e| format!("{outcome}: {e}"))?;
    Ok(true)
}

/// Ends quietly when what the output is piped into (head, less) does
fn end_with_the_pipe() {
    #[cfg(unix)]
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
}

fn list_recipes(args: &[String]) -> Result<bool, String> {
    parse(args, &[], &[])?;
    let recipes = latest_recipes(&creator_dir()?)?;
    end_with_the_pipe();
    for r in recipes {
        println!("{} | {}", r.name, r.full_id());
    }
    Ok(true)
}

fn library(args: &[String]) -> Result<bool, String> {
    let args = parse(args, &["--new", "--json"], &[])?;
    let has = |f: &str| args.flags.iter().any(|g| g == f);
    let names: Vec<String> = if args.rest.is_empty() { STORES.iter().map(|s| s.0.to_string()).collect() } else { args.rest.clone() };
    if let Some(name) = names.iter().find(|n| !has_library(n)) {
        return Err(unknown_store(name));
    }
    let creator = creator_dir()?;
    let (recipes, stores) = (latest_recipes(&creator)?, Stores::new());
    end_with_the_pipe();
    let mut ok = true;
    let mut all = serde_json::Map::new();
    for name in &names {
        // a store that isn't signed in doesn't stop the others
        let mut games = match stores.library(name, &recipes) {
            Ok(games) => games,
            Err(e) => {
                ok = false;
                all.insert(name.clone(), json!({ "error": e }));
                if !has("--json") {
                    println!("{name}: {e}\n");
                }
                continue;
            }
        };
        games.sort_by_key(|g| norm(&g.title));
        let (total, with) = (games.len(), games.iter().filter(|g| !g.recipes.is_empty()).count());
        if has("--new") {
            games.retain(|g| g.recipes.is_empty());
        }
        if has("--json") {
            all.insert(name.clone(), json!({ "games": games }));
            continue;
        }
        let without = if has("--new") { format!(", {} without", games.len()) } else { String::new() };
        println!("{name} ({total} games, {with} with recipes{without})");
        let width = |f: fn(&crate::catalog::LibraryGame) -> &str| games.iter().map(|g| f(g).chars().count()).max().unwrap_or(0);
        let (title, key) = (width(|g| &g.title), width(|g| &g.key));
        for g in &games {
            println!("{}", format!("  {:title$}  {:key$}  {:22}  {}", g.title, g.key, g.platforms.join(","), g.recipes.join(" ")).trim_end());
        }
        println!();
    }
    if has("--json") {
        println!("{}", serde_json::Value::Object(all));
    }
    Ok(ok)
}

fn files(args: &[String]) -> Result<bool, String> {
    let args = parse(args, &[], &[])?;
    let [cart] = &args.rest[..] else { return Err(usage()) };
    let is_file = Path::new(cart).is_file() || [".kzp", ".kzr"].iter().any(|e| cart.ends_with(e));
    let image = if is_file { cart.into() } else { made_cart(cart)? };
    let entries = contents::list(&image)?;
    end_with_the_pipe();
    if !is_file {
        println!("{}", image.display());
    }
    for e in entries.iter().filter(|e| !e.is_directory()) {
        let target = if let Kind::Link(to) = &e.kind { format!(" -> {to}") } else { String::new() };
        println!("{:>13}  {}{target}", e.size, e.path);
    }
    let (count, size) = contents::total(&entries);
    println!("{size:>13}  in {count} files ({} unpacked)", contents::size_text(size));
    Ok(true)
}

/// The cart of a recipe that was made here
fn made_cart(id: &str) -> Result<PathBuf, String> {
    let creator = creator_dir()?;
    let recipes = latest_recipes(&creator)?;
    let places = Places::new(creator);
    let unverified = Builds::load(&places.builds).unverified(&places.all(), &recipes);
    let cart = |r: &Recipe| places.made(r).or_else(|| {
        let index = recipes.iter().position(|o| o.full_id() == r.full_id())?;
        unverified[index].as_ref().map(|u| u.file.clone())
    });
    let recipe = find(id, &recipes, |r| cart(r).is_some())?;
    cart(recipe).ok_or_else(|| format!("{} isn't built yet: `kazeta-creator build {id}`", recipe.name))
}

fn media(args: &[String]) -> Result<bool, String> {
    let args = parse(args, &["--json"], &[])?;
    let creator = creator_dir()?;
    let recipes = latest_recipes(&creator)?;
    let checksums = Checksums::load(&creator);
    let collection = Collection::load(&Places::new(creator).collection)?;
    end_with_the_pipe();
    if !args.flags.is_empty() {
        println!("{}", serde_json::to_string(&collection).map_err(|e| e.to_string())?);
        return Ok(true);
    }
    for (uuid, m) in &collection.media {
        println!("{} ({}, {uuid})", m.name, crate::media::size_text(m.size));
        for (path, e) in &m.files {
            let mut parts = vec![if path == FLASHED { format!("{} (flashed)", e.name) } else { e.name.clone() }];
            parts.extend([&e.recipe, &e.hash].into_iter().filter(|t| !t.is_empty()).cloned());
            parts.extend(e.runtime.clone());
            parts.extend(e.written.map(|t| format!("written {}", date(t))));
            parts.push(match e.standing(&recipes, &checksums) {
                Standing::Current => "up to date",
                Standing::Unknown => "no recipe known",
                Standing::Unverified => "not verified",
                Standing::Outdated => "OUTDATED",
            }.into());
            if e.checked.as_ref().is_some_and(|c| c.outcome == Outcome::Damaged) {
                parts.push("DAMAGED".into());
            }
            println!("  {}", parts.join(" | "));
        }
        println!();
    }
    Ok(true)
}

fn unknown_store(name: &str) -> String {
    format!("{name} isn't one of the stores: {}", STORES.iter().map(|s| s.0).collect::<Vec<_>>().join(", "))
}

fn login(args: &[String]) -> Result<bool, String> {
    let (store, answer) = match args {
        [store] => (store, ""),
        [store, answer] => (store, answer.as_str()),
        _ => return Err(usage()),
    };
    if !has_library(store) {
        return Err(unknown_store(store));
    }
    if store == "steam" && (answer.is_empty() || answer.starts_with(['+', '-'])) {
        return Err("give your Steam user name: kazeta-creator login steam <user>".into());
    }
    system::catch_interrupts();
    let task = Task::on_console();
    if answer.is_empty() {
        println!("{}", sign_in_help(store));
    }
    Stores::new().login(store, answer, &task, &open_page)?;
    task.say(&format!("Signed in to {}", store_title(store)));
    Ok(true)
}

fn open_page(url: &str) {
    let mut command = if cfg!(windows) { Command::new("explorer") } else { Command::new("xdg-open") };
    // the address is printed too
    let _ = crate::command::run_quietly({
        command.arg(url);
        command
    });
}

fn status(args: &[String]) -> Result<bool, String> {
    let args = parse(args, &["--json"], &[])?;
    let all = Stores::new().status();
    if !args.flags.is_empty() {
        let all: serde_json::Map<String, serde_json::Value> = STORES.iter().map(|(name, _)| {
            let Status { signed_in, error } = all.get(*name).cloned().unwrap_or_default();
            let mut store = json!({ "signed_in": signed_in });
            if let Some(e) = error {
                store["error"] = e.into();
            }
            (name.to_string(), store)
        }).collect();
        println!("{}", serde_json::Value::Object(all));
        return Ok(true);
    }
    for (name, _) in STORES {
        let status = all.get(name).cloned().unwrap_or_default();
        println!("{name:7} {}", status.error.unwrap_or(if status.signed_in { "signed in".into() } else { "not signed in".into() }));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_recipes() {
        let db = recipes::parse("
- {name: A, id: a, provider: gog, platform: linux}
- {name: A, id: a, provider: humble, platform: linux}
- {name: B, id: b, provider: steam, platform: windows}
- {name: R, id: r-1.0, kind: runtime}
").unwrap();
        let own = Recipe { local: Some("b.yaml".into()), ..db[2].clone() };
        let both = [db[2].clone(), own];
        let g = |id: &str| find(id, &both, |_| false).map(Recipe::full_id);
        assert_eq!((g("b:steam:windows").unwrap(), g("b:steam:windows:local").unwrap()), ("b:steam:windows".into(), "b:steam:windows:local".into()));
        assert!(g("b").unwrap_err().contains("b:steam:windows:local"));
        let f = |id: &str| find(id, &db, |_| false).map(Recipe::full_id);
        assert_eq!(f("b").unwrap(), "b:steam:windows");
        assert_eq!(f("a:gog").unwrap(), "a:gog:linux");
        assert_eq!(f("r-1.0").unwrap(), "r-1.0");
        assert!(f("a").unwrap_err().contains("a:humble:linux") && f("b:gog").is_err() && f("b:steam:windows:x").is_err());
        assert_eq!(find("a", &db, |r| has_library(&r.provider)).unwrap().provider, "gog");
    }

    #[test]
    fn parses_arguments() {
        let list = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let args = parse(&list(&["a", "--legacy", "-o", "x", "b", "--output=y"]), &["--legacy"], &["-o", "--output"]).unwrap();
        assert_eq!((args.rest, args.flags.len(), args.values["-o"].as_str(), args.values["--output"].as_str()), (list(&["a", "b"]), 1, "x", "y"));
        assert!(parse(&list(&["--what"]), &[], &[]).is_err() && parse(&list(&["-o"]), &[], &["-o"]).is_err());
    }
}
