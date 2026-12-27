//! The steps of a DLC build that need root: mounting its base game, unmounting it, checking and removing
//! what overlayfs wrote. They're done by one process of this program (`__root`), started with pkexec at
//! the first of them, so the password is asked for once, in the system's own dialog (on the terminal
//! where there's no desktop). It takes a line per step and answers with a line, and can only do these
//! steps, in the build's own directories.

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use super::{Work, failed, is_safe_id, system};
use system::is_mount;

/// The command that does the steps
pub const ROOT: &str = "__root";

const READY: &str = "ready";
const DONE: &str = "done";
const FAILED: &str = "failed";

// ---- the build's side

pub struct Root {
    id: String,
    /// Started when first needed. A refusal is kept, so it isn't asked for again while cleaning up
    helper: RefCell<Option<Result<Helper, String>>>,
}

struct Helper {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Root {
    pub fn new(id: &str) -> Root {
        Root { id: id.into(), helper: RefCell::new(None) }
    }

    pub fn mount(&self, base_cart: &Path) -> Result<(), String> {
        let cart = std::path::absolute(base_cart).map_err(failed(base_cart))?;
        let cart = cart.to_str().filter(|c| !c.contains('\n')).ok_or("the base game cart's path can't be used")?;
        self.step(&format!("mount {cart}"), "Failed to mount the DLC on top of its base game")
    }

    pub fn unmount(&self) -> Result<(), String> {
        self.step("unmount", "Failed to unmount the DLC, is something still using it?")
    }

    /// Unmounts also what's still in use
    pub fn detach(&self) -> Result<(), String> {
        self.step("detach", "Failed to unmount the DLC")
    }

    pub fn check(&self) -> Result<(), String> {
        self.step("check", "the DLC deletes or replaces files of its game")
    }

    pub fn remove(&self) -> Result<(), String> {
        self.step("remove", "Failed to remove the DLC's build directories")
    }

    /// Also done after an interruption, which the helper ignores
    fn step(&self, step: &str, error: &str) -> Result<(), String> {
        let mut helper = self.helper.borrow_mut();
        let helper = helper.get_or_insert_with(|| Helper::start(&self.id)).as_mut().map_err(|e| e.clone())?;
        if helper.input.as_mut().is_some_and(|i| writeln!(i, "{step}").is_ok()) && helper.answer() == DONE {
            Ok(())
        } else {
            Err(error.into())
        }
    }
}

impl Helper {
    fn start(id: &str) -> Result<Helper, String> {
        let program = std::env::current_exe().map_err(|e| e.to_string())?;
        let dir = std::env::current_dir().map_err(|e| e.to_string())?;
        let mut child = Command::new("pkexec").arg(program).arg(ROOT).arg(dir).arg(id)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|e| format!("can't run pkexec: {e}"))?;
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().ok_or("pkexec has no output")?);
        let mut helper = Helper { child, input, output };
        if helper.answer() == READY {
            return Ok(helper);
        }
        Err(if system::interrupted() { "Cancelled" } else { "making DLC needs root to mount its base game, which wasn't allowed" }.into())
    }

    /// Empty if it ended
    fn answer(&mut self) -> String {
        let mut line = String::new();
        let _ = self.output.read_line(&mut line);
        line.trim_end().to_string()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // it ends with its input
        self.input = None;
        let _ = self.child.wait();
    }
}

// ---- the helper

/// `__root <kazeta-creator's directory> <id>`
pub fn serve(dir: &Path, id: &str) -> Result<(), String> {
    // Ctrl+C reaches it as well, but the build still needs it to clean up
    system::ignore_interrupts();
    if !is_safe_id(id, "._") {
        return Err(format!("not an id: '{id}'"));
    }
    std::env::set_current_dir(dir).map_err(failed(dir))?;
    let work = Work::new(id, true);
    answer_steps(&work, io::stdin().lock(), io::stdout());
    // the build ended without unmounting, e.g. because it was killed
    unmount(&work, true).map_err(|_| "Failed to unmount the DLC".into())
}

fn answer_steps(work: &Work, input: impl BufRead, mut output: impl Write) {
    let mut answer = |text: &str| writeln!(output, "{text}").and_then(|_| output.flush()).is_ok();
    if !answer(READY) {
        return;
    }
    for line in input.lines() {
        let Ok(line) = line else { return };
        let result = match line.split_once(' ').unwrap_or((&line, "")) {
            ("mount", cart) => mount(work, Path::new(cart)),
            ("unmount", "") => unmount(work, false),
            ("detach", "") => unmount(work, true),
            ("check", "") => check(work),
            ("remove", "") => remove(work),
            _ => Err(format!("unknown step: {line}")),
        };
        if let Err(e) = &result {
            eprintln!("{e}");
        }
        if !answer(if result.is_ok() { DONE } else { FAILED }) {
            return;
        }
    }
}

/// Output is for answers, so programs only get to show errors
fn run(command: &mut Command) -> Result<(), String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let status = command.stdin(Stdio::null()).stdout(Stdio::null()).status().map_err(|e| format!("can't run {name}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("{name} failed ({status})")) }
}

fn mount(work: &Work, base_cart: &Path) -> Result<(), String> {
    run(Command::new("mount").args(["-t", "erofs", "-o", "ro,loop"]).arg(base_cart).arg(&work.base))?;
    // as Kazeta mounts carts, but without metacopy, which would leave files in the DLC that need
    // the game's copy, and without redirect_dir, so renaming a game's directory copies it
    let mut options = OsString::new();
    for (name, dir) in [("lowerdir=", &work.base), (",upperdir=", &work.layer), (",workdir=", &work.overlay_work)] {
        options.push(name);
        options.push(std::path::absolute(dir).map_err(failed(dir))?);
    }
    options.push(",xino=off,metacopy=off,redirect_dir=off,index=off");
    run(Command::new("mount").args(["-t", "overlay", "overlay", "-o"]).arg(options).arg(&work.cart))
}

fn unmount(work: &Work, detach: bool) -> Result<(), String> {
    for dir in [&work.cart, &work.base] {
        if is_mount(dir) {
            run(Command::new("umount").args(detach.then_some("-l")).arg(dir))?;
        }
    }
    Ok(())
}

/// Needs root as the opaque attribute is a trusted.* one
fn check(work: &Work) -> Result<(), String> {
    let found = system::deletions(&work.layer).map_err(failed(&work.layer))?;
    if found.is_empty() { Ok(()) } else { Err(format!("DLC can't delete or replace the game's files:\n{}", found.join("\n"))) }
}

/// Overlayfs' work directory and whiteouts belong to root
fn remove(work: &Work) -> Result<(), String> {
    if is_mount(&work.cart) || is_mount(&work.base) {
        return Err(format!("{} is still mounted", work.cart.display()));
    }
    run(Command::new("rm").arg("-rf").args([&work.layer, &work.base, &work.overlay_work]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_each_step() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-root-{}", std::process::id()));
        let mut work = Work::new("game", true);
        for d in [&mut work.cart, &mut work.base, &mut work.overlay_work, &mut work.layer] {
            *d = dir.join(&d);
            std::fs::create_dir_all(d).unwrap();
        }
        let mut out = Vec::new();
        answer_steps(&work, "unmount\nremove\nremove /\nsh\n".as_bytes(), &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "ready\ndone\ndone\nfailed\nfailed\n");
        assert!(work.cart.exists() && !work.layer.exists() && !work.base.exists() && !work.overlay_work.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
