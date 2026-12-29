//! Steam, through Valve's steamcmd, kept with its sign-in in a directory of its own (it's run with
//! another HOME, so it doesn't touch the Steam client's ~/.steam).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use portable_pty::CommandBuilder;

use super::{Stores, Wanted, fetch, unique, write_private};
use crate::catalog::LibraryGame;
use crate::command::{Task, lock, output, run_quietly};
use crate::recipes::Recipe;

const URL: &str = if cfg!(windows) {
    "https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip"
} else {
    "https://client-update.steamstatic.com/installer/steamcmd_linux.tar.gz"
};
const EXPIRED: &str = "The Steam sign-in expired: sign in again";

pub fn user_file(stores: &Stores) -> PathBuf {
    stores.config.join("steam-user")
}

fn program(stores: &Stores) -> PathBuf {
    stores.steamcmd.join(if cfg!(windows) { "steamcmd.exe" } else { "steamcmd.sh" })
}

/// A new steamcmd would ask for the password in the middle of a download
pub fn signed_in(stores: &Stores) -> bool {
    user_file(stores).is_file() && program(stores).is_file()
}

/// steamcmd, downloaded from Valve when missing (it updates itself), and its HOME
fn steamcmd(stores: &Stores, task: &Task) -> Result<(PathBuf, PathBuf), String> {
    let dir = &stores.steamcmd;
    let (program, home) = (program(stores), dir.join("home"));
    fs::create_dir_all(&home).map_err(|e| format!("{}: {e}", home.display()))?;
    if !program.is_file() {
        task.say("Downloading steamcmd from Valve");
        let archive = dir.join("steamcmd.archive");
        fetch(URL, &archive, None, task)?;
        let mut tar = Command::new("tar"); // (Windows' own also unpacks zip files)
        tar.arg("-xf").arg(&archive).arg("-C").arg(dir);
        let unpacked = output(tar);
        let _ = fs::remove_file(&archive);
        unpacked.map_err(|e| format!("Can't unpack steamcmd: {e}"))?;
    }
    Ok((program, home))
}

pub fn login(stores: &Stores, user: &str, task: &Arc<Task>) -> Result<(), String> {
    let (program, home) = steamcmd(stores, task)?;
    let mut cmd = CommandBuilder::new(program);
    cmd.args(["+login", user, "+quit"]);
    cmd.env("HOME", home);
    // asks for the password and the Steam Guard code, then keeps the sign-in
    task.run_command(cmd)?;
    write_private(&user_file(stores), user)
}

type Info = BTreeMap<String, String>;

pub struct Steam<'a> {
    stores: &'a Stores,
    user: String,
    /// {app: {name, type, oslist, installdir}}, kept as listing them takes minutes
    apps_file: PathBuf,
    apps: BTreeMap<String, Info>,
}

impl Steam<'_> {
    pub fn new(stores: &Stores) -> Result<Steam<'_>, String> {
        if !signed_in(stores) {
            return Err("Not signed in to Steam".into());
        }
        let user = fs::read_to_string(user_file(stores)).map_err(|_| "Not signed in to Steam")?;
        let apps_file = stores.cache.join("steam-apps.json");
        let apps = fs::read(&apps_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Ok(Steam { stores, user: user.trim().into(), apps_file, apps })
    }

    /// What steamcmd prints for these commands, signed in
    fn query(&self, commands: &[&str]) -> Result<String, String> {
        let (program, home) = steamcmd(self.stores, &Task::default())?;
        let mut cmd = Command::new(program);
        cmd.args(["+login", &self.user]).args(commands).arg("+quit").env("HOME", home);
        let (_, text, messages) = run_quietly(cmd)?;
        let text = text + &messages;
        if ["Cached credentials not found", "Invalid Password", "password:", "Login Failure"].iter().any(|t| text.contains(t)) {
            return Err(EXPIRED.into());
        }
        Ok(text)
    }

    /// The apps of the account's licenses
    fn licenses(&self) -> Result<Vec<String>, String> {
        let apps = licensed_apps(&self.query(&["+licenses_print"])?);
        if apps.is_empty() { Err("steamcmd didn't list any game".into()) } else { Ok(apps) }
    }

    /// Fills in what isn't known yet of these apps
    fn fill_in(&mut self, apps: &[String]) -> Result<(), String> {
        let new: Vec<String> = apps.iter().filter(|a| !self.apps.contains_key(*a)).cloned().collect();
        for batch in new.chunks(500) {
            let mut commands = vec!["+app_info_update", "1"];
            for app in batch {
                commands.extend(["+app_info_print", app]);
            }
            self.apps.extend(app_infos(&self.query(&commands)?));
            for app in batch {
                self.apps.entry(app.clone()).or_default(); // nothing is known of some
            }
            write_private(&self.apps_file, &serde_json::to_string_pretty(&self.apps).unwrap_or_default())?;
        }
        Ok(())
    }

    fn info(&self, app: &str, key: &str) -> &str {
        self.apps.get(app).and_then(|i| i.get(key)).map_or("", String::as_str)
    }

    /// The games of the account, without DLC, tools and so on
    pub fn library(&mut self, recipes: &[&Recipe]) -> Result<Vec<LibraryGame>, String> {
        let apps = self.licenses()?;
        self.fill_in(&apps)?;
        Ok(apps.into_iter().filter(|a| self.info(a, "type").eq_ignore_ascii_case("game")).map(|key| {
            let dir = self.info(&key, "installdir").to_lowercase();
            let uses = |r: &&&Recipe| r.steam_app_id.as_ref() == Some(&key) || (!dir.is_empty() && r.sources.iter()
                .any(|s| s.uri.as_deref().and_then(|u| u.strip_prefix("steam://")).is_some_and(|d| d.to_lowercase() == dir)));
            let name = self.info(&key, "name");
            LibraryGame {
                title: if name.is_empty() { key.clone() } else { name.into() },
                platforms: self.info(&key, "oslist").split(',').filter(|o| !o.is_empty()).map(str::to_string).collect(),
                recipes: recipes.iter().filter(uses).map(|r| r.id.clone()).collect(),
                folder: Some(self.info(&key, "installdir").to_string()).filter(|d| !d.is_empty()),
                key,
            }
        }).collect())
    }

    /// Which of these apps the account has a license for, with their names
    pub fn owned(&mut self, apps: &[String]) -> Result<Vec<(String, String)>, String> {
        let licenses = self.licenses()?;
        let owned: Vec<String> = apps.iter().filter(|a| licenses.contains(a)).cloned().collect();
        self.fill_in(&owned)?;
        Ok(owned.into_iter().map(|app| {
            let name = self.info(&app, "name").to_string();
            (app, if name.is_empty() { "DLC".into() } else { name })
        }).collect())
    }

    /// The app installed in a directory (its case doesn't matter, like for Steam on Windows)
    fn app_of(&mut self, recipe: &Recipe, dir: &str) -> Result<Option<String>, String> {
        let known = self.apps.keys().filter(|a| self.info(a, "installdir").eq_ignore_ascii_case(dir)).cloned();
        let likely: Vec<String> = unique(recipe.steam_app_id.iter().cloned().chain(known));
        self.fill_in(&likely)?;
        let find = |s: &Self, apps: &[String]| apps.iter().find(|a| s.info(a, "installdir").eq_ignore_ascii_case(dir)).cloned();
        if let Some(app) = find(self, &likely) {
            return Ok(Some(app));
        }
        let apps = self.licenses()?;
        self.fill_in(&apps)?;
        Ok(find(self, &apps))
    }

    /// Installs games with their owned DLC, as the Steam client does
    pub fn install(&mut self, wanted: &Wanted, task: &Arc<Task>) -> Result<(), String> {
        for dir in &wanted.dirs {
            let local = dir.file_name().unwrap_or_default().to_string_lossy();
            let source = wanted.recipe.sources.iter().find(|s| s.local_name().as_deref() == Some(&*local));
            let name = source.and_then(|s| s.name()).unwrap_or(&local);
            let branch = source.and_then(|s| s.branch.as_deref());
            let app = self.app_of(wanted.recipe, name)?.ok_or_else(|| format!("No Steam app of the account installs in {name}"))?;
            // under another name until it's complete: a stopped download continues there the next time
            let mut part = OsString::from(dir);
            part.push(".part");
            let part = PathBuf::from(part);
            fs::create_dir_all(dir.parent().unwrap_or(dir)).map_err(|e| format!("{}: {e}", dir.display()))?;
            let (program, home) = steamcmd(self.stores, task)?;
            let version = branch.map(|b| format!(" (branch {b})")).unwrap_or_default();
            task.say(&format!("Installing Steam app {app}{version} in {}", dir.display()));
            let mut cmd = CommandBuilder::new(program);
            cmd.args(["+@sSteamCmdForcePlatformType", &wanted.recipe.platform, "+force_install_dir"]);
            cmd.arg(&part);
            cmd.args(["+login", &self.user, "+app_update", &app]);
            if let Some(branch) = branch {
                cmd.args(["-beta", branch]);
            }
            cmd.args(["validate", "+quit"]);
            cmd.env("HOME", home);
            let done = format!("Success! App '{app}' fully installed");
            let result = task.run_command(cmd);
            let installed = lock(&task.term).lines().iter().any(|l| l.contains(&done));
            if task.is_cancelled() {
                return Err("Cancelled".into());
            }
            if result.is_err() || !installed {
                return Err(format!("Installing Steam app {app} failed, see the log. What was downloaded is kept for the next try"));
            }
            let _ = fs::remove_dir_all(part.join("steamapps"));
            fs::rename(&part, dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Ok(())
    }
}

/// From lines such as " - Apps : 215, 211,  (2 in total)"
fn licensed_apps(out: &str) -> Vec<String> {
    let lists = out.lines().filter_map(|l| {
        let (name, apps) = l.split_once(':')?;
        name.trim_end().ends_with("Apps").then_some(apps)
    });
    let ids = lists.flat_map(|l| l.split('(').next().unwrap_or_default().split(','))
        .map(|a| a.trim().to_string()).filter(|a| !a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()));
    unique(ids)
}

/// The apps' information, printed as blocks of nested "key" "value" lines, indented by depth
fn app_infos(out: &str) -> BTreeMap<String, Info> {
    let mut apps = BTreeMap::new();
    let mut app: Option<(String, Info)> = None;
    let mut section = String::new();
    for line in out.lines() {
        let line = line.trim_end();
        let depth = line.len() - line.trim_start_matches('\t').len();
        let mut quoted = line.split('"').skip(1).step_by(2);
        let (key, value) = (quoted.next(), quoted.next());
        match (depth, key, value) {
            (0, Some(id), None) if line == format!("\"{id}\"") && id.bytes().all(|b| b.is_ascii_digit()) => {
                app = Some((id.into(), Info::new()));
                section.clear();
            }
            (0, _, _) if line == "}" => apps.extend(app.take()),
            (1, Some(name), None) => section = name.into(),
            (2, Some(key), Some(value)) => {
                let wanted = match section.as_str() {
                    "common" => ["name", "type", "oslist"].contains(&key),
                    "config" => key == "installdir",
                    _ => false,
                };
                if let Some((_, info)) = app.as_mut().filter(|_| wanted) {
                    info.entry(key.into()).or_insert(value.into());
                }
            }
            _ => {}
        }
    }
    apps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_steamcmd() {
        assert_eq!(licensed_apps("License packageID 1:\n - State\t: Active\n - Apps\t: 215, 211,  (2 in total)\n - Apps\t: 211, 70,  (2 in total)\n - Depots\t: 9,  (1 in total)\n"),
            ["215", "211", "70"]);
        let infos = app_infos("AppID : 70, change number : 1\n\"70\"\n{\n\t\"common\"\n\t{\n\t\t\"name\"\t\t\"Half-Life\"\n\t\t\"type\"\t\t\"Game\"\n\t\t\"assets\"\n\t\t{\n\t\t\t\"name\"\t\t\"x\"\n\t\t}\n\t\t\"oslist\"\t\t\"windows,linux\"\n\t}\n\t\"config\"\n\t{\n\t\t\"installdir\"\t\t\"Half-Life\"\n\t}\n\t\"extended\"\n\t{\n\t\t\"name\"\t\t\"y\"\n\t}\n}\n\"71\"\n{\n}\n");
        assert_eq!(infos["70"]["name"], "Half-Life");
        assert_eq!(infos["70"]["oslist"], "windows,linux");
        assert_eq!(infos["70"]["installdir"], "Half-Life");
        assert_eq!(infos["70"].len(), 4);
        assert!(infos["71"].is_empty());
    }
}
