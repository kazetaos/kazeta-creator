//! Epic, through legendary (Heroic's Epic backend), with a configuration of its own that shares Heroic's
//! sign-in.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use portable_pty::CommandBuilder;
use serde_json::Value;

use super::{Stores, Wanted, forget_deleted, heroic_tool, install_in_place, match_titles, text};
use crate::catalog::{LibraryGame, norm};
use crate::command::{Task, output};
use crate::recipes::Recipe;

const CONFIG: &str = "LEGENDARY_CONFIG_PATH";

fn tool(stores: &Stores) -> Result<(PathBuf, PathBuf), String> {
    let config = stores.config.join("legendary");
    Ok((heroic_tool("legendary", "legendaryConfig/legendary", &config)?, config))
}

pub fn signed_in(stores: &Stores) -> Result<bool, String> {
    Ok(tool(stores)?.1.join("user.json").is_file())
}

fn run(stores: &Stores, args: &[&str], task: &Arc<Task>) -> Result<(), String> {
    let (bin, config) = tool(stores)?;
    let mut cmd = CommandBuilder::new(bin);
    cmd.args(args);
    cmd.env(CONFIG, config);
    task.run_command(cmd)
}

pub fn login(stores: &Stores, code: &str, task: &Arc<Task>) -> Result<(), String> {
    if !code.is_empty() {
        return run(stores, &["auth", "--code", code], task);
    }
    run(stores, &["auth", "--disable-webview"], task)
}

fn games(stores: &Stores, platform: &str) -> Result<Vec<Value>, String> {
    if !signed_in(stores)? {
        return Err("Not signed in to Epic".into());
    }
    let (bin, config) = tool(stores)?;
    let mut cmd = Command::new(bin);
    cmd.args(["list", "--json", "--platform", platform]).env(CONFIG, config);
    let out = output(cmd).map_err(|e| format!("Can't list the Epic library: {e}"))?;
    serde_json::from_str(&out).map_err(|e| format!("Can't list the Epic library: {e}"))
}

/// The directory the game is made for, as Heroic names it
fn folder(game: &Value) -> &str {
    game["metadata"]["customAttributes"]["FolderName"]["value"].as_str().filter(|f| !f.is_empty()).unwrap_or(text(game, "app_name"))
}

pub fn library(stores: &Stores, recipes: &[&Recipe]) -> Result<Vec<LibraryGame>, String> {
    Ok(games(stores, "Windows")?.iter().map(|g| {
        let title = g["app_title"].as_str().unwrap_or(text(g, "app_name"));
        let uri = format!("epic://{}", folder(g));
        let uses = |r: &&&Recipe| norm(&r.name) == norm(title) || r.sources.iter().any(|s| s.uri.as_deref() == Some(&uri));
        let mut platforms: Vec<String> = g["asset_infos"].as_object().into_iter().flatten().map(|(p, _)| p.to_lowercase()).collect();
        platforms.sort();
        if platforms.is_empty() {
            platforms.push("windows".into());
        }
        LibraryGame {
            title: title.into(), key: text(g, "app_name").into(), platforms,
            recipes: recipes.iter().filter(uses).map(|r| r.id.clone()).collect(),
        }
    }).collect())
}

pub fn install(stores: &Stores, wanted: &Wanted, task: &Arc<Task>) -> Result<(), String> {
    let platform = if wanted.recipe.platform == "linux" { "Linux" } else { "Windows" };
    let games = games(stores, platform)?;
    let titles: Vec<String> = games.iter().map(|g| norm(text(g, "app_title"))).collect();
    for dir in &wanted.dirs {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        let mut found: Vec<&Value> = games.iter().filter(|g| folder(g) == name).collect();
        if found.is_empty() && wanted.dirs.len() == 1 {
            found = match_titles(&wanted.recipe.name, &titles).into_iter().map(|i| &games[i]).collect();
        }
        let [game] = found[..] else {
            return Err(format!("No game in the Epic library goes in {name}"));
        };
        let (app, base) = (text(game, "app_name"), dir.parent().unwrap_or(dir).to_string_lossy());
        task.say(&format!("Installing {} in {}", text(game, "app_title"), dir.display()));
        let installed = tool(stores)?.1.join("installed.json");
        forget_deleted(dir, &installed, |games| games.as_object_mut().is_some_and(|g| g.remove(app).is_some()))?;
        // without DLC, and with only the required selective downloads
        install_in_place(dir, text(game, "app_title"), || run(stores, &["-y", "install", app, "--base-path", &base,
            "--game-folder", &name, "--platform", platform, "--skip-sdl", "--skip-dlcs"], task))?;
    }
    Ok(())
}
