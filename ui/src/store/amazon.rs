//! Amazon, through nile (Heroic's Amazon Games backend), found and configured as legendary for Epic.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use portable_pty::CommandBuilder;
use serde_json::Value;

use super::{Stores, Wanted, HeroicTool, forget_deleted, install_in_place, match_titles, recipes_by_title, text};
use crate::catalog::{LibraryGame, norm};
use crate::command::{Task, output};
use crate::recipes::Recipe;

/// nile keeps its files in the `nile` directory of this one
const CONFIG: &str = "NILE_CONFIG_PATH";

const NILE: HeroicTool = HeroicTool {
    name: "nile",
    shared: "nile_config/nile",
    version: "1.2.0",
    linux: ("https://github.com/imLinguin/nile/releases/download/v1.2.0/nile_linux_x86_64", "4fffd339ea80e7df"),
    windows: ("https://github.com/imLinguin/nile/releases/download/v1.2.0/nile_windows_x86_64.exe", "2d3b0fea5e317eae"),
    needs_python: false,
};

fn config(stores: &Stores) -> Result<PathBuf, String> {
    let config = stores.config.join("nile");
    NILE.configure(&config.join("nile"))?;
    Ok(config)
}

pub fn signed_in(stores: &Stores) -> Result<bool, String> {
    let dir = config(stores)?.join("nile");
    // nile's list of accounts, empty after signing out
    let accounts = fs::read(dir.join("user.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    Ok(match accounts {
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        _ => dir.join("current_user.json").is_file(),
    })
}

fn run(stores: &Stores, args: &[&str], task: &Arc<Task>) -> Result<(), String> {
    let config = config(stores)?;
    let mut cmd = CommandBuilder::new(NILE.get(stores, task)?);
    cmd.args(args);
    cmd.env(CONFIG, config);
    task.run_command(cmd)
}

pub fn login(stores: &Stores, answer: &str, task: &Arc<Task>) -> Result<(), String> {
    if !answer.is_empty() {
        return Err("Amazon's sign-in can't be finished with an answer given before it starts".into());
    }
    run(stores, &["auth", "--login"], task)
}

/// (id, title) of the library's games, after syncing it with Amazon
fn games(stores: &Stores) -> Result<Vec<(String, String)>, String> {
    if !signed_in(stores)? {
        return Err("Not signed in to Amazon".into());
    }
    let (bin, config) = (NILE.get(stores, &Task::default())?, config(stores)?);
    let run = |args: &[&str]| {
        let mut cmd = Command::new(&bin);
        cmd.args(args).env(CONFIG, &config);
        output(cmd)
    };
    // without a connection the games known from before are still listed
    let _ = run(&["library", "sync"]);
    let out = run(&["library", "list", "--json"]).map_err(|e| format!("Can't list the Amazon library: {e}"))?;
    let games: Vec<Value> = serde_json::from_str(&out).map_err(|e| format!("Can't list the Amazon library: {e}"))?;
    Ok(games.iter().map(|g| &g["product"]).filter(|p| !text(p, "title").is_empty())
        .map(|p| (text(p, "id").to_string(), text(p, "title").to_string())).collect())
}

pub fn library(stores: &Stores, recipes: &[&Recipe]) -> Result<Vec<LibraryGame>, String> {
    let games = games(stores)?;
    let mut used = recipes_by_title(recipes, &games);
    // a recipe's directory is the title, as Heroic names the install folder
    let titles: Vec<String> = games.iter().map(|g| norm(&g.1)).collect();
    for r in recipes {
        for dir in r.sources.iter().filter_map(|s| s.uri.as_deref()?.strip_prefix("amazon://")) {
            for i in match_titles(dir, &titles) {
                let ids = used.entry(games[i].0.clone()).or_default();
                if !ids.contains(&r.id) {
                    ids.push(r.id.clone());
                }
            }
        }
    }
    Ok(games.into_iter().map(|(key, title)| LibraryGame {
        title, platforms: vec!["windows".into()], recipes: used.remove(&key).unwrap_or_default(), folder: None, key,
    }).collect())
}

pub fn install(stores: &Stores, wanted: &Wanted, task: &Arc<Task>) -> Result<(), String> {
    let games = games(stores)?;
    let titles: Vec<String> = games.iter().map(|g| norm(&g.1)).collect();
    for dir in &wanted.dirs {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        let mut found: Vec<usize> = (0..games.len()).filter(|i| titles[*i] == norm(&name)).collect();
        if found.is_empty() && wanted.dirs.len() == 1 {
            found = match_titles(&wanted.recipe.name, &titles);
        }
        let [i] = found[..] else {
            return Err(format!("No game in the Amazon library goes in {name}"));
        };
        let (id, title) = &games[i];
        task.say(&format!("Installing {title} in {}", dir.display()));
        let installed = config(stores)?.join("nile/installed.json");
        forget_deleted(dir, &installed, |games| games.as_array_mut().is_some_and(|games| {
            let before = games.len();
            games.retain(|g| text(g, "id") != id);
            games.len() < before
        }))?;
        install_in_place(dir, title, || run(stores, &["install", id, "--path", &dir.to_string_lossy()], task))?;
    }
    Ok(())
}
