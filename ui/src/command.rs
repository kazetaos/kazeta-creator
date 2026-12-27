//! Runs the builder and the stores' tools. Those the user follows run on a pseudo-terminal (also available on
//! Windows), so they show their progress and can ask for passwords and codes like in a terminal.

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::build::system::interrupted;
use crate::host::packaged_recipes;
use crate::places::data_dir;
use crate::term::Term;

/// Another thread's panic doesn't make the data unusable here
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// kazeta-creator's directory, with contentdb.yaml: $KAZETA_CREATOR_DIR, or the closest one at or
/// above the current directory or this program. An AppImage or Flatpak has its own recipes, and makes
/// carts in a directory of its own
pub fn find_creator_dir() -> Option<PathBuf> {
    let is_creator = |d: &Path| d.join("contentdb.yaml").is_file();
    if let Some(dir) = std::env::var_os("KAZETA_CREATOR_DIR") {
        return std::path::absolute(dir).ok().filter(|d| is_creator(d));
    }
    let program = std::env::current_exe().ok().filter(|_| packaged_recipes().is_none());
    let starts = [std::env::current_dir().ok(), program];
    starts.iter().flatten().flat_map(|p| p.ancestors()).find(|d| is_creator(d)).map(Path::to_path_buf).or_else(|| {
        packaged_recipes()?;
        let work = data_dir().join("work");
        std::fs::create_dir_all(&work).ok()?;
        Some(work)
    })
}

/// Runs a program without a terminal. Returns whether it succeeded, its output and its messages
pub fn run_quietly(mut cmd: Command) -> Result<(bool, String, String), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.stdin(Stdio::null()).output()
        .map_err(|e| format!("can't run {}: {e}", cmd.get_program().to_string_lossy()))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    Ok((out.status.success(), text(&out.stdout), text(&out.stderr)))
}

/// Runs a program and returns what it prints, or the last of its messages if it fails
pub fn output(cmd: Command) -> Result<String, String> {
    match run_quietly(cmd)? {
        (true, out, _) => Ok(out),
        (false, _, err) => Err(err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("the command failed").to_string()),
    }
}

/// A running task, shared between its thread and the UI
#[derive(Default)]
pub struct Task {
    pub term: Mutex<Term>,
    /// 0 to 1, for tasks that aren't commands
    pub progress: Mutex<Option<f32>>,
    input: Mutex<Option<Box<dyn Write + Send>>>,
    /// What the UI itself is asking for, and where the answer goes
    asking: Mutex<Option<(String, mpsc::Sender<String>)>>,
    cancelled: AtomicBool,
    /// Follows the task on the terminal this program runs on, for the command line
    console: Option<Console>,
}

impl Task {
    /// A task of the command line: what it says and its commands' output are printed, what's typed goes
    /// to them, and Ctrl+C cancels it
    pub fn on_console() -> Arc<Task> {
        let task = Arc::new(Task { console: Some(Console::default()), ..Task::default() });
        let t = Arc::downgrade(&task);
        thread::spawn(move || {
            while let Some(task) = t.upgrade() {
                if let Some(c) = &task.console {
                    c.show_progress(*lock(&task.progress));
                }
                drop(task);
                thread::sleep(Duration::from_millis(500));
            }
        });
        task
    }

    pub fn say(&self, text: &str) {
        if let Some(c) = &self.console {
            c.print(format!("{text}\n").as_bytes());
        }
        lock(&self.term).say(text);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || (self.console.is_some() && interrupted())
    }

    /// What the command is asking for, if it's waiting for an answer
    pub fn prompt(&self) -> Option<String> {
        if let Some((question, _)) = &*lock(&self.asking) {
            return Some(question.clone());
        }
        lock(&self.input).is_some().then(|| lock(&self.term).prompt()).flatten()
    }

    /// Asks the user a question of the UI's own, and waits for the answer
    pub fn ask(self: &Arc<Self>, question: &str) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        *lock(&self.asking) = Some((question.into(), tx));
        if let Some(c) = &self.console {
            c.print(format!("{question} ").as_bytes());
            c.listen(self);
        }
        loop {
            if self.is_cancelled() {
                *lock(&self.asking) = None;
                return Err("Cancelled".into());
            }
            if self.console.as_ref().is_some_and(|c| c.closed.load(Ordering::Relaxed)) {
                *lock(&self.asking) = None;
                return Err(format!("{question} no answer"));
            }
            if let Ok(answer) = rx.recv_timeout(Duration::from_millis(50)) {
                return Ok(answer.trim().to_string());
            }
        }
    }

    pub fn answer(&self, text: &str) {
        if let Some((_, answer)) = lock(&self.asking).take() {
            let _ = answer.send(text.into());
            return;
        }
        if let Some(input) = lock(&self.input).as_mut() {
            // Enter is a carriage return on a terminal
            let _ = input.write_all(format!("{text}\r").as_bytes()).and_then(|_| input.flush());
        }
    }

    /// Runs a command on a terminal until it ends
    pub fn run_command(self: &Arc<Self>, mut cmd: CommandBuilder) -> Result<(), String> {
        cmd.env("TERM", "dumb");
        cmd.env("PYTHONUNBUFFERED", "1");
        if self.is_cancelled() {
            return Err("Cancelled".into());
        }
        // wide enough that lines, such as sign-in addresses, aren't wrapped by the programs
        let (rows, cols) = self.console.as_ref().and_then(|_| terminal_size()).unwrap_or((50, 160));
        let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
        let pty = native_pty_system().openpty(size).map_err(fail)?;
        let mut reader = pty.master.try_clone_reader().map_err(fail)?;
        *lock(&self.input) = Some(pty.master.take_writer().map_err(fail)?);
        let mut child = pty.slave.spawn_command(cmd).map_err(fail)?;
        drop(pty.slave);
        let _typing = self.console.as_ref().map(|c| {
            c.listen(self);
            Typing::start()
        });
        let task = self.clone();
        let (done_tx, done) = std::sync::mpsc::channel::<()>();
        thread::spawn(move || {
            let mut buf = [0; 16384];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                lock(&task.term).write(&buf[..n]);
                if let Some(c) = &task.console {
                    c.print(&buf[..n]);
                }
            }
            drop(done_tx);
        });
        let mut stopping: Option<Instant> = None;
        let mut ended_input = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(e) => break Err(e.to_string()),
            }
            if self.is_cancelled() {
                match stopping {
                    None => {
                        // Ctrl+C first, so commands can clean up (the builder unmounts the base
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
            // nobody can answer: the command gets the end of its input
            let closed = self.console.as_ref().is_some_and(|c| c.closed.load(Ordering::Relaxed));
            if closed && ended_input.elapsed() > Duration::from_secs(1) && self.prompt().is_some() {
                ended_input = Instant::now();
                self.type_in(b"\x04");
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
        self.type_in(b"\x03");
    }

    fn type_in(&self, bytes: &[u8]) {
        if let Some(input) = lock(&self.input).as_mut() {
            let _ = input.write_all(bytes).and_then(|_| input.flush());
        }
    }

    /// The command's error message, or its last line
    fn last_error(&self) -> String {
        let lines = lock(&self.term).lines();
        lines.iter().rfind(|l| l.contains("ERROR")).or_else(|| lines.iter().rfind(|l| !l.trim().is_empty()))
            .map_or("The command failed".into(), |l| l.trim().trim_start_matches("ERROR: ").to_string())
    }
}

/// The terminal of the command line
#[derive(Default)]
struct Console {
    /// Whether the progress is what the last line shows
    progress: Mutex<bool>,
    listening: AtomicBool,
    /// Whether there's no more input
    closed: AtomicBool,
}

impl Console {
    fn print(&self, bytes: &[u8]) {
        let mut shown = lock(&self.progress);
        let mut out = std::io::stdout().lock();
        if std::mem::take(&mut *shown) {
            let _ = out.write_all(b"\r\x1b[K");
        }
        let _ = out.write_all(bytes).and_then(|_| out.flush());
    }

    fn show_progress(&self, progress: Option<f32>) {
        if !std::io::stdout().is_terminal() {
            return;
        }
        let mut shown = lock(&self.progress);
        let mut out = std::io::stdout().lock();
        let _ = match progress {
            Some(p) => write!(out, "\r  {:.0}%\x1b[K", p * 100.0),
            None if *shown => write!(out, "\r\x1b[K"),
            None => return,
        };
        let _ = out.flush();
        *shown = progress.is_some();
    }

    /// Passes on what's typed from now on: lines to a question of ours, everything to a command
    fn listen(&self, task: &Arc<Task>) {
        if self.listening.swap(true, Ordering::Relaxed) {
            return;
        }
        if !can_read_input() {
            self.closed.store(true, Ordering::Relaxed);
            return;
        }
        let task = Arc::downgrade(task);
        thread::spawn(move || {
            let mut buf = [0; 1024];
            let mut line = Vec::new();
            loop {
                let n = std::io::stdin().read(&mut buf).unwrap_or(0);
                let Some(task) = task.upgrade() else { return };
                if n == 0 {
                    if !line.is_empty() {
                        task.answer(&String::from_utf8_lossy(&line));
                    }
                    if let Some(c) = &task.console {
                        c.closed.store(true, Ordering::Relaxed);
                    }
                    return;
                }
                if lock(&task.asking).is_none() {
                    task.type_in(&buf[..n]);
                    continue;
                }
                for b in &buf[..n] {
                    if *b == b'\n' {
                        task.answer(&String::from_utf8_lossy(&std::mem::take(&mut line)));
                    } else {
                        line.push(*b);
                    }
                }
            }
        });
    }
}

/// Whether reading what's typed is possible: a program in the background would be stopped
fn can_read_input() -> bool {
    #[cfg(unix)]
    return !std::io::stdin().is_terminal() || unsafe { libc::tcgetpgrp(0) == libc::getpgrp() };
    #[cfg(not(unix))]
    true
}

fn terminal_size() -> Option<(u16, u16)> {
    #[cfg(unix)]
    {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        (unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut size) } == 0 && size.ws_col > 0).then_some((size.ws_row.max(1), size.ws_col))
    }
    #[cfg(not(unix))]
    None
}

/// While a command runs, the terminal passes on each key without showing it: the command's own terminal
/// does, or doesn't for passwords. Ctrl+C still interrupts this program
struct Typing {
    #[cfg(unix)]
    before: Option<libc::termios>,
}

impl Typing {
    #[cfg(unix)]
    fn start() -> Typing {
        let mut before: libc::termios = unsafe { std::mem::zeroed() };
        if !can_read_input() || unsafe { libc::tcgetattr(0, &mut before) } != 0 {
            return Typing { before: None };
        }
        let mut now = before;
        now.c_lflag &= !(libc::ICANON | libc::ECHO);
        now.c_iflag &= !libc::ICRNL;
        now.c_cc[libc::VMIN] = 1;
        now.c_cc[libc::VTIME] = 0;
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &now) };
        Typing { before: Some(before) }
    }

    #[cfg(not(unix))]
    fn start() -> Typing {
        Typing {}
    }
}

impl Drop for Typing {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(before) = &self.before {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, before) };
        }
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
    fn asks() {
        let task = Arc::new(Task::default());
        let t = task.clone();
        let asker = thread::spawn(move || (t.ask("Key:"), t.ask("More:")));
        for answer in ["Key:", "More:"] {
            while task.prompt().as_deref() != Some(answer) {
                thread::sleep(Duration::from_millis(5));
            }
            if answer == "Key:" { task.answer(" abc ") } else { task.cancel() }
        }
        assert_eq!(asker.join().unwrap(), (Ok("abc".into()), Err("Cancelled".into())));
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
