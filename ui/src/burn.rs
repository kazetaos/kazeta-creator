//! Burning carts to CDs, DVDs and Blu-ray discs, as files on a data disc (which Kazeta plays like a card with
//! them), with `xorriso`. It also reads them back: right after burning, the system still has the old view of
//! the disc.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::fs::{self, File};

use xxhash_rust::xxh3::Xxh3Default;

use crate::collection::utc_date;
use crate::command::{Task, lock};
use crate::media::{read_back, size_text};
use crate::play::stop;

pub const TOOL: &str = "xorriso";
/// What the file system takes besides the files, and what's written after them, generously
const EXTRA: u64 = 4 << 20;

/// The space files of this size need on a disc
pub fn space_for(files: u64) -> u64 {
    files + EXTRA
}

/// What a disc's file system is known by, made up before burning: when that was, to a hundredth of a second
pub struct DiscId {
    /// As xorriso takes it
    date: String,
    /// As the system shows it
    pub uuid: String,
}

impl DiscId {
    pub fn new() -> DiscId {
        DiscId::at(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default())
    }

    fn at(time: Duration) -> DiscId {
        let minutes: String = utc_date(time.as_secs()).chars().filter(char::is_ascii_digit).collect();
        let date = format!("{minutes}{:02}{:02}", time.as_secs() % 60, time.subsec_millis() / 10);
        let part = |from: usize| &date[from..from + 2];
        let uuid = format!("{}-{}-{}-{}-{}-{}-{}", &date[..4], part(4), part(6), part(8), part(10), part(12), part(14));
        DiscId { date, uuid }
    }
}

/// A disc's name: what ISO 9660 allows of a game's id
pub fn disc_label(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).take(32).collect()
}

fn name(file: &Path) -> String {
    file.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// The files' hashes, before a disc is used up for them. `files` has those they should have, if known
pub fn hashes(task: &Task, files: &[(&Path, Option<&str>)]) -> Result<Vec<String>, String> {
    let sizes: Vec<u64> = files.iter().map(|(f, _)| fs::metadata(f).map(|m| m.len()).map_err(|e| format!("{}: {e}", f.display()))).collect::<Result<_, _>>()?;
    let total = sizes.iter().sum::<u64>().max(1) as f32;
    let mut before = 0;
    let mut out = Vec::new();
    for ((file, expected), size) in files.iter().zip(sizes) {
        let hash = File::open(file).and_then(|mut f| read_back(&mut f, size, &mut |n| {
            *lock(&task.progress) = Some((before + n) as f32 / total);
            !task.is_cancelled()
        })).map_err(|e| if task.is_cancelled() { "Cancelled".into() } else { format!("{}: {e}", file.display()) })?;
        let hash = format!("{hash:016x}");
        if expected.is_some_and(|e| e != hash) {
            return Err(format!("{} is damaged (its checksum changed): rebuild it. Nothing was burned", name(file)));
        }
        before += size;
        out.push(hash);
    }
    Ok(out)
}

/// Burns files to the top level of a disc, erasing it first if it's a used rewritable one. `device` is as
/// xorriso takes it. If this fails, a disc that can be written once can't be used any more
pub fn write(task: &Task, device: &str, files: &[&Path], label: &str, id: &DiscId) -> Result<(), String> {
    let mut command = xorriso();
    // (no more sessions: some drives can't read a disc that could get more)
    command.args(["-outdev", device, "-blank", "as_needed", "-close", "on", "-padding", "300k"])
        .args(["-joliet", "on", "-volid", label, "-volume_date", "uuid", &id.date]);
    for file in files {
        command.arg("-map").arg(std::path::absolute(file).map_err(|e| e.to_string())?).arg(format!("/{}", name(file)));
    }
    // everyone can read them, whoever they belong to here
    command.args(["-chown_r", "0", "/", "--", "-chgrp_r", "0", "/", "--", "-chmod_r", "a+r,a-w", "/", "--", "-commit"]);
    let (mut child, messages) = start(task, command.stdout(Stdio::null()))?;
    let (mut stopping, mut finishing) = (false, false);
    let mut said = Vec::new();
    loop {
        if task.is_cancelled() && !stopping {
            // never killed: it has to end the burning, or the drive hangs
            stopping = true;
            task.say("Stopping, which can take a minute");
            stop(&mut child);
        }
        match messages.lines.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => match percent(&line) {
                Some(p) => {
                    *lock(&task.progress) = Some(p);
                    if p >= 0.999 && !finishing {
                        finishing = true;
                        task.say("Finishing the disc, which can take a few minutes");
                    }
                }
                None => note(task, line, &mut said),
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    *lock(&task.progress) = None;
    let status = child.wait().map_err(|e| e.to_string())?;
    if stopping && !status.success() {
        Err("Cancelled".into())
    } else if status.success() {
        Ok(())
    } else {
        Err(format!("Burning failed: {}", reason(&said)))
    }
}

/// Reads the files back from the disc and compares their hashes. Returns false if that was cancelled
pub fn check(task: &Task, device: &str, files: &[(&Path, &str)]) -> Result<bool, String> {
    let total = files.iter().map(|(f, _)| fs::metadata(f).map_or(0, |m| m.len())).sum::<u64>().max(1) as f32;
    let mut done = 0;
    for (file, expected) in files {
        let mut command = xorriso();
        command.args(["-osirrox", "on", "-indev", device, "-concat", "append", "-"]).arg(format!("/{}", name(file))).arg("--");
        let (mut child, messages) = start(task, command.stdout(Stdio::piped()))?;
        let mut data = child.stdout.take().ok_or("xorriso has no output")?;
        let mut hash = Xxh3Default::new();
        let mut buf = vec![0; 1 << 20];
        loop {
            if task.is_cancelled() {
                drop(data);
                stop(&mut child);
                let _ = child.wait();
                *lock(&task.progress) = None;
                return Ok(false);
            }
            match data.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    hash.update(&buf[..n]);
                    done += n as u64;
                    *lock(&task.progress) = Some(done as f32 / total);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("The disc can't be read: {e}")),
            }
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        let mut said = Vec::new();
        let _ = messages.reader.join();
        messages.lines.iter().filter(|l| is_problem(l)).for_each(|l| note(task, l, &mut said));
        if !status.success() {
            return Err(format!("{} can't be read from the disc: {}", name(file), reason(&said)));
        }
        if format!("{:016x}", hash.digest()) != *expected {
            return Err(format!("{} on the disc differs from what was burned: the disc or the drive may be bad", name(file)));
        }
    }
    *lock(&task.progress) = None;
    Ok(true)
}

fn xorriso() -> Command {
    let mut command = Command::new(TOOL);
    // without the user's own settings; the first problem ends it
    command.args(["-no_rc", "-abort_on", "FAILURE", "-return_with", "FAILURE", "32"]);
    command
}

struct Messages {
    lines: mpsc::Receiver<String>,
    reader: JoinHandle<()>,
}

/// Starts xorriso, whose messages come line by line
fn start(task: &Task, command: &mut Command) -> Result<(Child, Messages), String> {
    if task.is_cancelled() {
        return Err("Cancelled".into());
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0); // Ctrl+C is for this program
    let mut child = command.stdin(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Can't run {TOOL}: {e}"))?;
    let errors = child.stderr.take().ok_or("xorriso has no messages")?;
    let (tx, lines) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut errors = BufReader::new(errors);
        let mut line = Vec::new();
        // read to the end whatever happens: it would be stopped by a closed pipe
        while matches!(errors.read_until(b'\n', &mut line), Ok(1..)) {
            let _ = tx.send(String::from_utf8_lossy(&line).trim_end().to_string());
            line.clear();
        }
    });
    Ok((child, Messages { lines, reader }))
}

/// How much is written, in xorriso's `UPDATE : Writing:  79232s    3.4%   fifo  99%  buf  50%`
fn percent(line: &str) -> Option<f32> {
    let (number, _) = line.split_once("Writing:")?.1.split_once('%')?;
    number.split_whitespace().last()?.parse::<f32>().ok().map(|p| p / 100.0)
}

fn is_problem(line: &str) -> bool {
    [" : SORRY : ", " : MISHAP : ", " : FAILURE : ", " : FATAL : "].iter().any(|s| line.contains(s))
}

/// Shows a message in the log, except those that only tell it's still busy
fn note(task: &Task, line: String, said: &mut Vec<String>) {
    if !line.trim().is_empty() && !line.contains(" : UPDATE : ") {
        task.say(&line);
        said.push(line);
    }
}

/// The first problem is the cause of the others
fn reason(said: &[String]) -> String {
    said.iter().find(|l| is_problem(l)).and_then(|l| l.splitn(3, " : ").nth(2)).unwrap_or("see the log").trim().to_string()
}

/// How a disc that's too small is reported
pub fn too_large(files: u64, space: u64) -> String {
    format!("Not enough space: {} needed, the disc has {}", size_text(space_for(files)), size_text(space))
}

/// A file to burn
pub struct Item {
    /// What it's a cart of; None for a runtime
    pub recipe: Option<crate::recipes::Recipe>,
    pub file: PathBuf,
    /// The hash it should have, if known
    pub hash: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_discs() {
        let id = DiscId::at(Duration::from_millis(1_798_331_909_070));
        assert_eq!((id.date.as_str(), id.uuid.as_str()), ("2026122700382907", "2026-12-27-00-38-29-07"));
        assert_eq!(disc_label("a-short-hike"), "A_SHORT_HIKE");
        assert_eq!(disc_label(&"x".repeat(40)).len(), 32);
    }

    #[test]
    fn reads_messages() {
        assert_eq!(percent("xorriso : UPDATE : Writing:      79232s    3.5%   fifo  99%  buf  50%"), Some(0.035));
        assert_eq!(percent("xorriso : UPDATE :       1 files added in 1 seconds"), None);
        let said = ["Media current: DVD-R", "xorriso : FATAL : Image size 9s exceeds free space on media 5s", "xorriso : aborting : -abort_on 'FAILURE' encountered 'FATAL'"];
        assert_eq!(reason(&said.map(String::from)), "Image size 9s exceeds free space on media 5s");
        assert_eq!(reason(&[]), "see the log");
    }

    /// To a file instead of a disc
    #[cfg(unix)]
    #[test]
    fn burns_and_checks() {
        if !crate::build::tools::is_installed(TOOL) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-burn", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (cart, runtime, disc) = (dir.join("game_12345.kzp"), dir.join("windows-3.0.kzr"), dir.join("disc.iso"));
        fs::write(&cart, (0..3_000_000u32).map(|n| (n * 7 / 3) as u8).collect::<Vec<u8>>()).unwrap();
        fs::write(&runtime, "runtime").unwrap();
        fs::write(&disc, "").unwrap();
        let task = Task::default();
        assert!(hashes(&task, &[(&cart, Some("0"))]).unwrap_err().contains("damaged"));
        let hash = hashes(&task, &[(&cart, None), (&runtime, None)]).unwrap();
        let device = format!("stdio:{}", disc.display());
        let id = DiscId::new();
        write(&task, &device, &[&cart, &runtime], "GAME", &id).unwrap();
        assert_eq!(check(&task, &device, &[(&cart, &hash[0]), (&runtime, &hash[1])]), Ok(true));
        assert!(check(&task, &device, &[(&cart, &hash[1])]).unwrap_err().contains("differs"));
        assert!(check(&task, &device, &[(&dir.join("other.kzp"), &hash[1])]).unwrap_err().contains("can't be read"));
        // the date it's known by is in the volume descriptor
        let image = fs::read(&disc).unwrap();
        assert!(image.windows(16).any(|w| w == id.date.as_bytes()));
        // no room for anything
        assert!(write(&task, "stdio:/dev/full", &[&cart], "GAME", &id).unwrap_err().starts_with("Burning failed: "));
        task.cancel();
        assert_eq!(write(&task, &device, &[&cart], "GAME", &id), Err("Cancelled".into()));
        fs::remove_dir_all(dir).unwrap();
    }
}
