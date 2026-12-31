//! Plays carts with Kazeta, installed on this computer: `kazeta <cart> [<DLC>]` runs the game the way the
//! console does, with its saves in Kazeta's data directory.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::builds::Builds;
use crate::command::{Task, lock};
use crate::host::{self, in_flatpak};
use crate::jobs::State;
use crate::media::runtimes_in;
use crate::places::Places;
use crate::recipes::{Recipe, answers, base_game};

/// Whether there's a Kazeta for this system
pub const CAN_PLAY: bool = cfg!(target_os = "linux");

const KAZETA: &str = "kazeta";

pub fn is_installed() -> bool {
    if in_flatpak() {
        return host::command("which").arg(KAZETA).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|d| d.join(KAZETA).is_file())
}

/// The carts to give Kazeta to play a recipe's cart: DLC is played on top of its base game, and both with the
/// carts that have the user's CD keys, as on the console
pub fn carts(cart: &Path, recipe: &Recipe, recipes: &[Recipe], places: &Places) -> Result<Vec<PathBuf>, String> {
    let own: Vec<String> = answers(recipe, recipes).iter().map(|r| r.full_id()).filter(|id| *id != recipe.full_id()).collect();
    let mut keys: Vec<PathBuf> = Vec::new();
    if !own.is_empty() {
        let made = Builds::load(&places.builds).unverified(&[&places.content, &places.creator], recipes);
        keys.extend(recipes.iter().zip(made).filter(|(r, _)| own.contains(&r.full_id())).filter_map(|(_, made)| Some(made?.file)));
    }
    if recipe.extends.is_none() {
        return Ok([vec![cart.into()], keys].concat());
    }
    let base = base_game(recipe, recipes).ok_or("The recipe of its base game wasn't found")?;
    let base_cart = places.made(base).ok_or_else(|| format!("This is DLC: build the package of {} first", base.name))?;
    // DLC that is a game of its own goes on top
    Ok([vec![base_cart], keys, vec![cart.into()]].concat())
}

/// Kazeta runs a game without its runtime when it doesn't find that, or can't choose between several versions
fn check_runtime(carts: &[PathBuf], recipe: &Recipe, recipes: &[Recipe], places: &Places) -> Result<(), String> {
    let base = base_game(recipe, recipes);
    let Some(name) = recipe.runtime.as_deref().or_else(|| base?.runtime.as_deref()) else { return Ok(()) };
    let beside = carts.iter().rev().filter_map(|c| c.parent());
    let found: Vec<Vec<PathBuf>> = beside.chain([places.runtimes.as_path()]).map(|d| runtimes_in(d, name)).collect();
    if found.iter().any(|f| f.len() == 1) {
        return Ok(());
    }
    let dir = places.runtimes.display();
    if found.iter().any(|f| f.len() > 1) {
        return Err(format!("There are several versions of the {name} runtime in {dir}, and Kazeta can't tell which to use: keep one"));
    }
    Err(match places.runtime(name) {
        Some(made) => format!("Kazeta looks for the {name} runtime in {dir}: move {} there", made.display()),
        None => format!("The {name} runtime is missing: put it in {dir}"),
    })
}

/// Plays until the game ends
pub fn play(task: &Task, cart: &Path, recipe: &Recipe, recipes: &[Recipe], places: &Places) -> Result<State, String> {
    let carts = carts(cart, recipe, recipes, places)?;
    check_runtime(&carts, recipe, recipes, places)?;
    // a second one would unmount the first one's game
    if is_running() {
        return Err("Kazeta is already running".into());
    }
    let mut command = host::command(KAZETA);
    command.args(&carts);
    let code = run(task, command, &places.builds.with_file_name("play.log"))?;
    let lines = lock(&task.term).lines();
    if !lines.iter().any(|l| l.starts_with("+ gamescope")) {
        return Err(reason(&lines).unwrap_or("Kazeta couldn't start the game, see the log").into());
    }
    if let Some(log) = game_log(recipe, recipes, places) {
        task.say(&format!("The game's own output is in {}", log.display()));
    }
    Ok(match code {
        _ if task.is_cancelled() => State::Done("Stopped".into()),
        0 => State::Done("Played".into()),
        // some games always do this
        n => State::Unverified(format!("The game ended with exit status {n}: if it didn't work, see the log")),
    })
}

/// Runs Kazeta until it ends, and returns its exit status. It's on its own, away from this program's terminal,
/// with its output in a file: if this program is killed, the game goes on and Kazeta still cleans up after
/// it. For the same reason stopping only asks it to end, however long it takes
fn run(task: &Task, mut command: Command, log: &Path) -> Result<i32, String> {
    let fail = |e: std::io::Error| format!("Can't run Kazeta: {e}");
    fs::create_dir_all(log.parent().unwrap_or(Path::new("."))).map_err(fail)?;
    let out = File::create(log).map_err(fail)?;
    command.stdin(Stdio::null()).stdout(out.try_clone().map_err(fail)?).stderr(out);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut output = File::open(log).map_err(fail)?;
    let mut child = command.spawn().map_err(fail)?;
    let mut stopping = false;
    loop {
        let ended = child.try_wait().map_err(fail)?;
        if task.is_cancelled() && !stopping {
            stopping = true;
            stop(&mut child);
        }
        let mut new = Vec::new();
        let _ = output.read_to_end(&mut new);
        let new: Vec<u8> = new.into_iter().flat_map(|b| if b == b'\n' { vec![b'\r', b] } else { vec![b] }).collect();
        lock(&task.term).write(&new);
        if let Some(status) = ended {
            return Ok(status.code().unwrap_or(1));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Asks a program to end
pub fn stop(child: &mut Child) {
    #[cfg(unix)]
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    #[cfg(not(unix))]
    let _ = child.kill();
}

/// Why Kazeta didn't start a game. What follows it is about cleaning up
fn reason(lines: &[String]) -> Option<&str> {
    lines.iter().map(|l| l.as_str())
        .find(|l| ["Failed to ", "Not starting ", "No cart info ", "Too many DLC", "Cart "].iter().any(|s| l.starts_with(s)))
}

/// What the game printed, in its save. The DLC's when it has saves of its own
fn game_log(recipe: &Recipe, recipes: &[Recipe], places: &Places) -> Option<PathBuf> {
    let ids = [Some(recipe), base_game(recipe, recipes)];
    let profiles: Vec<PathBuf> = fs::read_dir(places.runtimes.parent()?.join("saves")).ok()?.flatten().map(|e| e.path()).collect();
    ids.iter().flatten().flat_map(|r| profiles.iter().map(|p| p.join(&r.id).join(".kazeta/var/run.log")))
        .filter_map(|log| Some((fs::metadata(&log).ok()?.modified().ok()?, log)))
        .max().map(|(_, log)| log)
}

/// Whether this user runs Kazeta already
#[cfg(target_os = "linux")]
fn is_running() -> bool {
    use std::os::unix::fs::MetadataExt;
    let user = unsafe { libc::getuid() };
    if in_flatpak() {
        return host::command("pgrep").args(["-x", "-U", &user.to_string(), KAZETA]).stdout(Stdio::null()).status().is_ok_and(|s| s.success());
    }
    fs::read_dir("/proc").into_iter().flatten().flatten()
        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter(|e| e.metadata().is_ok_and(|m| m.uid() == user))
        .any(|e| fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim_end() == KAZETA))
}

#[cfg(not(target_os = "linux"))]
fn is_running() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_a_game_needs() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-play", std::process::id()));
        let places = Places { creator: dir.join("creator"), content: dir.join("content"), runtimes: dir.join("runtimes"), builds: dir.join("b"), collection: dir.join("m"), output: None };
        for d in [&places.creator, &places.content, &places.runtimes] {
            fs::create_dir_all(d).unwrap();
        }
        let recipes = crate::recipes::parse("
- {name: Game, id: game, provider: gog, platform: windows, runtime: windows, xxh3sum: aaaaabbbbb}
- {name: More, id: more, provider: gog, platform: windows, extends: game}
- {name: Own, id: own, provider: gog, platform: linux, runtime: none}
").unwrap();
        let dlc = places.content.join("more_ccccc.kzp");
        assert!(carts(&dlc, &recipes[1], &recipes, &places).unwrap_err().contains("build the package of Game"));
        let game = places.content.join("game_aaaaa.kzp");
        fs::write(&game, "").unwrap();
        let both = carts(&dlc, &recipes[1], &recipes, &places).unwrap();
        assert_eq!(both, [game.clone(), dlc]);

        // DLC runs on its base game's runtime
        let check = |r: usize| check_runtime(&both, &recipes[r], &recipes, &places);
        assert_eq!(check(2), Ok(()));
        assert!(check(1).unwrap_err().contains("is missing"));
        fs::write(places.creator.join("windows-3.0.kzr"), "").unwrap();
        assert!(check(0).unwrap_err().contains("move "));
        fs::write(places.runtimes.join("windows-3.0.kzr"), "").unwrap();
        assert_eq!((check(0), check(1)), (Ok(()), Ok(())));
        fs::write(places.runtimes.join("windows-3.1.kzr"), "").unwrap();
        assert!(check(0).unwrap_err().contains("several versions"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plays_with_cd_keys() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-play-keys", std::process::id()));
        let places = Places { creator: dir.join("creator"), content: dir.join("content"), runtimes: dir.join("runtimes"), builds: dir.join("b"), collection: dir.join("m"), output: None };
        fs::create_dir_all(&places.content).unwrap();
        let recipes = crate::recipes::parse("
- {name: Game, id: game, provider: disc, platform: windows, exec: a.exe, xxh3sum: aaaaabbbbb}
- {name: Game key, id: game-key, provider: disc, platform: windows, extends: game, ask: {K: {question: '?'}}}
- {name: More, id: more, provider: disc, platform: windows, exec: a.exe, extends: game}
- {name: More key, id: more-key, provider: disc, platform: windows, extends: game, ask: {K: {question: '?'}}}
- {name: Other, id: other, provider: disc, platform: windows, exec: a.exe}
- {name: Addition, id: addition, provider: disc, platform: windows, extends: game}
").unwrap();
        let file = |name: &str| places.content.join(name);
        for name in ["game_aaaaa.kzp", "game-key_bbbbb.kzp", "more_ccccc.kzp", "addition_eeeee.kzp"] {
            fs::write(file(name), "").unwrap();
        }
        let played = |r: usize, name: &str| -> Vec<String> {
            carts(&file(name), &recipes[r], &recipes, &places).unwrap().iter().map(|c| c.file_name().unwrap().to_string_lossy().into_owned()).collect()
        };
        // those that were made
        assert_eq!(played(2, "more_ccccc.kzp"), ["game_aaaaa.kzp", "game-key_bbbbb.kzp", "more_ccccc.kzp"]);
        fs::write(file("more-key_ddddd.kzp"), "").unwrap();
        assert_eq!(played(0, "game_aaaaa.kzp"), ["game_aaaaa.kzp", "game-key_bbbbb.kzp", "more-key_ddddd.kzp"]);
        assert_eq!(played(2, "more_ccccc.kzp"), ["game_aaaaa.kzp", "game-key_bbbbb.kzp", "more-key_ddddd.kzp", "more_ccccc.kzp"]);
        assert_eq!(played(4, "other_fffff.kzp"), ["other_fffff.kzp"]);
        assert_eq!(recipes.iter().map(|r| r.is_answer()).collect::<Vec<_>>(), [false, true, false, true, false, false]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn lets_kazeta_clean_up() {
        let log = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-play.log", std::process::id()));
        let task = Task::default();
        let mut command = Command::new("sh");
        command.args(["-c", "trap 'echo cleaned; exit 3' TERM; echo ready; while :; do sleep 0.05; done"]);
        thread::scope(|s| {
            s.spawn(|| {
                while !lock(&task.term).contains("ready") {
                    thread::sleep(Duration::from_millis(5));
                }
                task.cancel();
            });
            assert_eq!(run(&task, command, &log), Ok(3));
        });
        assert_eq!(lock(&task.term).lines(), ["ready", "cleaned"]);
        fs::remove_file(log).unwrap();
    }

    #[test]
    fn tells_why_a_game_did_not_start() {
        let lines: Vec<String> = ["+ pkexec /usr/bin/kazeta", "Mount helper failed: exit status: 126", "Failed to mount [\"a.kzp\"]", "+ pkexec", "Mount helper failed: exit status: 126"]
            .map(String::from).into();
        assert_eq!(reason(&lines), Some("Failed to mount [\"a.kzp\"]"));
    }
}
