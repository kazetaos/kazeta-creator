//! Runs kazeta-creator's scripts. Those the user follows run on a pseudo-terminal (also available on
//! Windows), so they show their progress and can ask for passwords and codes like in a terminal.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::term::Term;

/// Another thread's panic doesn't make the data unusable here
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };

/// kazeta-creator's directory, with contentdb.yaml: $KAZETA_CREATOR_DIR, or the closest one at or
/// above the current directory or this program
pub fn find_creator_dir() -> Option<PathBuf> {
    let is_creator = |d: &Path| d.join("contentdb.yaml").is_file() && d.join("kazeta-creator").is_file();
    if let Some(dir) = std::env::var_os("KAZETA_CREATOR_DIR") {
        return std::path::absolute(dir).ok().filter(|d| is_creator(d));
    }
    let starts = [std::env::current_dir().ok(), std::env::current_exe().ok()];
    starts.iter().flatten().flat_map(|p| p.ancestors()).find(|d| is_creator(d)).map(Path::to_path_buf)
}

/// Runs a script and returns what it prints, for JSON output
pub fn output(creator: &Path, script: &str, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new(PYTHON);
    cmd.arg(creator.join(script)).args(args).current_dir(creator).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|e| format!("can't run {PYTHON}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("the command failed").to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A running task, shared between its thread and the UI
#[derive(Default)]
pub struct Task {
    pub term: Mutex<Term>,
    /// 0 to 1, for tasks that aren't commands
    pub progress: Mutex<Option<f32>>,
    input: Mutex<Option<Box<dyn Write + Send>>>,
    cancelled: AtomicBool,
}

impl Task {
    pub fn say(&self, text: &str) {
        lock(&self.term).say(text);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// What the command is asking for, if it's waiting for an answer
    pub fn prompt(&self) -> Option<String> {
        lock(&self.input).is_some().then(|| lock(&self.term).prompt()).flatten()
    }

    pub fn answer(&self, text: &str) {
        if let Some(input) = lock(&self.input).as_mut() {
            // Enter is a carriage return on a terminal
            let _ = input.write_all(format!("{text}\r").as_bytes()).and_then(|_| input.flush());
        }
    }

    /// Runs one of kazeta-creator's scripts on a terminal until it ends
    pub fn run(self: &Arc<Self>, creator: &Path, script: &str, args: &[&str]) -> Result<(), String> {
        let mut cmd = CommandBuilder::new(PYTHON);
        cmd.arg(creator.join(script));
        cmd.args(args);
        cmd.cwd(creator);
        cmd.env("TERM", "dumb");
        cmd.env("PYTHONUNBUFFERED", "1");
        self.run_command(cmd)
    }

    fn run_command(self: &Arc<Self>, cmd: CommandBuilder) -> Result<(), String> {
        if self.is_cancelled() {
            return Err("Cancelled".into());
        }
        // wide enough that lines, such as sign-in addresses, aren't wrapped by the programs
        let size = PtySize { rows: 50, cols: 160, pixel_width: 0, pixel_height: 0 };
        let pty = native_pty_system().openpty(size).map_err(fail)?;
        let mut reader = pty.master.try_clone_reader().map_err(fail)?;
        *lock(&self.input) = Some(pty.master.take_writer().map_err(fail)?);
        let mut child = pty.slave.spawn_command(cmd).map_err(fail)?;
        drop(pty.slave);
        let task = self.clone();
        let (done_tx, done) = std::sync::mpsc::channel::<()>();
        thread::spawn(move || {
            let mut buf = [0; 16384];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                lock(&task.term).write(&buf[..n]);
            }
            drop(done_tx);
        });
        let mut stopping: Option<Instant> = None;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(e) => break Err(e.to_string()),
            }
            if self.is_cancelled() {
                match stopping {
                    None => {
                        // Ctrl+C first, so the scripts can clean up (kazeta-creator unmounts the base
                        // game of DLC)
                        self.interrupt();
                        stopping = Some(Instant::now());
                    }
                    Some(since) if since.elapsed() > Duration::from_secs(10) => {
                        kill_all(&mut *child);
                    }
                    Some(_) => {}
                }
            }
            thread::sleep(Duration::from_millis(50));
        };
        *lock(&self.input) = None;
        // Windows' pseudo-terminal only ends the output when it's closed
        drop(pty.master);
        let _ = done.recv_timeout(Duration::from_secs(2));
        match status {
            _ if self.is_cancelled() => Err("Cancelled".into()),
            Ok(status) if status.success() => Ok(()),
            Ok(_) => Err(self.last_error()),
            Err(e) => Err(e),
        }
    }

    fn interrupt(&self) {
        if let Some(input) = lock(&self.input).as_mut() {
            let _ = input.write_all(b"\x03").and_then(|_| input.flush());
        }
    }

    /// The command's error message, or its last line
    fn last_error(&self) -> String {
        let lines = lock(&self.term).lines();
        lines.iter().rfind(|l| l.contains("ERROR")).or_else(|| lines.iter().rfind(|l| !l.trim().is_empty()))
            .map_or("The command failed".into(), |l| l.trim().trim_start_matches("ERROR: ").to_string())
    }
}

/// The command and what it started: on a pseudo-terminal it leads a process group of its own
fn kill_all(child: &mut (dyn portable_pty::Child + Send + Sync)) {
    #[cfg(target_os = "linux")]
    if let Some(pid) = child.process_id() {
        unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
    }
    let _ = child.kill();
}

fn fail(e: impl std::fmt::Display) -> String {
    format!("can't run the command: {e}")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(task: &Arc<Task>, script: &str) -> Result<(), String> {
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", script]);
        task.run_command(cmd)
    }

    #[test]
    fn answers_prompts() {
        let task = Arc::new(Task::default());
        let t = task.clone();
        let asker = thread::spawn(move || {
            while t.prompt().is_none() {
                thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(t.prompt().as_deref(), Some("password:"));
            t.answer("secret");
        });
        sh(&task, "stty -echo; printf 'password: '; read x; echo; echo \"got ${#x}\"").unwrap();
        asker.join().unwrap();
        let lines = lock(&task.term).lines();
        assert_eq!(lines, ["password:", "got 6"]);
        assert_eq!(task.prompt(), None);
    }

    #[test]
    fn reports_errors() {
        let task = Arc::new(Task::default());
        assert_eq!(sh(&task, "echo 'ERROR: no such game'; echo bye; exit 1"), Err("no such game".into()));
    }

    #[test]
    fn cancels_with_an_interrupt() {
        let task = Arc::new(Task::default());
        let t = task.clone();
        thread::spawn(move || {
            while !lock(&t.term).contains("ready") {
                thread::sleep(Duration::from_millis(5));
            }
            t.cancel();
        });
        let start = Instant::now();
        assert_eq!(sh(&task, "trap 'echo cleaned; exit 1' INT; echo ready; sleep 30"), Err("Cancelled".into()));
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(lock(&task.term).contains("cleaned"));
    }
}
