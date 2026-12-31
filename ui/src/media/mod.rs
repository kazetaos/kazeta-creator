//! Putting carts on external media: copying the .kzp file to a file system on it, or writing it over
//! the whole drive; and reading them back to check them. Finding drives and opening them for writing is up to the operating system's
//! module (`linux`, or `other` where only copying is supported yet); the rest is shared.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use xxhash_rust::xxh3::Xxh3Default;

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(not(target_os = "linux"), path = "other.rs")]
mod platform;

pub use platform::{burners, discs, drives, eject, eject_disc, free_disc, mount, mount_disc, open_disc, open_for_flash, open_for_read};

/// Whether this system can write a cart over a whole drive
pub const CAN_FLASH: bool = cfg!(target_os = "linux");

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    /// Identifies the drive and the card in it, so a job never writes to another one that took its
    /// place (or its device name) since it was chosen
    pub id: String,
    pub name: String,
    /// Device name (/dev/sdb)
    pub device: String,
    pub size: u64,
    pub volumes: Vec<Volume>,
}

/// A file system on a drive
#[derive(Clone, Debug, PartialEq)]
pub struct Volume {
    pub id: String,
    /// The file system's UUID, or the flashed cart's. Empty if it has none
    pub uuid: String,
    pub label: String,
    pub fs: String,
    pub size: u64,
    /// Known when mounted
    pub free: Option<u64>,
    pub mount: Option<PathBuf>,
}

impl Volume {
    /// Whether it's a cart itself, written there by flashing, rather than a file system to keep carts in
    pub fn is_cart(&self) -> bool {
        self.fs == "erofs"
    }
}

/// A CD or DVD in a drive
#[derive(Clone, Debug, PartialEq)]
pub struct Disc {
    /// Identifies the disc: another one in the same drive has another
    pub id: String,
    /// The drive's name
    pub name: String,
    pub device: PathBuf,
    /// The name of its file system
    pub label: String,
    /// Its file system, if it has one, and where that's mounted
    pub volume: Option<String>,
    pub mount: Option<PathBuf>,
}

/// A disc that can be burned: a blank one, or a rewritable one
#[derive(Clone, Debug, PartialEq)]
pub struct Burner {
    /// Identifies the disc and the drive it's in
    pub id: String,
    /// The drive's name
    pub name: String,
    pub device: PathBuf,
    pub kind: DiscKind,
    pub blank: bool,
    /// Of the file system on it, empty if there's none
    pub label: String,
    pub uuid: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiscKind {
    pub name: &'static str,
    pub rewritable: bool,
    pub size: u64,
    /// Whether discs with more layers can be reported as this kind too
    pub may_be_larger: bool,
}

/// A kind of disc that can be burned, by UDisks2's name for it
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn disc_kind(media: &str) -> Option<DiscKind> {
    const CD: u64 = 737_000_000;
    const DVD: u64 = 4_700_000_000;
    const DVD_DL: u64 = 8_540_000_000;
    const BD: u64 = 25_000_000_000;
    let (name, rewritable, size, may_be_larger) = match media {
        "optical_cd_r" => ("CD-R", false, CD, false),
        "optical_cd_rw" => ("CD-RW", true, CD, false),
        "optical_dvd_r" => ("DVD-R", false, DVD, true),
        "optical_dvd_r_dl" => ("DVD-R DL", false, DVD_DL, false),
        "optical_dvd_rw" => ("DVD-RW", true, DVD, false),
        "optical_dvd_ram" => ("DVD-RAM", true, DVD, false),
        "optical_dvd_plus_r" => ("DVD+R", false, DVD, false),
        "optical_dvd_plus_r_dl" => ("DVD+R DL", false, DVD_DL, false),
        "optical_dvd_plus_rw" => ("DVD+RW", true, DVD, false),
        "optical_dvd_plus_rw_dl" => ("DVD+RW DL", true, DVD_DL, false),
        "optical_bd_r" => ("BD-R", false, BD, true),
        "optical_bd_re" => ("BD-RE", true, BD, true),
        _ => return None,
    };
    Some(DiscKind { name, rewritable, size, may_be_larger })
}

/// A disc's files, unmounted afterwards if they were mounted for this (the drive stays locked meanwhile)
pub struct MountedDisc {
    path: PathBuf,
    unmount: Option<String>,
}

impl MountedDisc {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for MountedDisc {
    fn drop(&mut self) {
        if let Some(volume) = &self.unmount {
            platform::unmount_disc(volume);
        }
    }
}

pub fn size_text(bytes: u64) -> String {
    match bytes as f64 {
        b if b >= 1e9 => format!("{:.1} GB", b / 1e9),
        b if b >= 1e6 => format!("{:.0} MB", b / 1e6),
        b => format!("{:.0} kB", b / 1e3),
    }
}

const CHUNK: usize = 4 << 20;
/// How much is written between waits for the drive, so the progress is the drive's and not the cache's
const SYNC_EVERY: u64 = 64 << 20;

/// Called with the bytes done; returns false to stop
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Cancelled")
}

fn read_chunk(file: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Copies `src` to `dst` until its end, and waits until it's on the drive. Returns its size and XXH3
fn write_synced(src: &mut impl Read, dst: &mut File, progress: Progress) -> io::Result<(u64, u64)> {
    let mut buf = vec![0; CHUNK];
    let mut hash = Xxh3Default::new();
    let (mut done, mut synced) = (0u64, 0u64);
    loop {
        let n = read_chunk(src, &mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
        done += n as u64;
        if done - synced >= SYNC_EVERY {
            dst.sync_data()?;
            synced = done;
        }
        if !progress(done) {
            return Err(cancelled());
        }
    }
    dst.sync_all()?;
    Ok((done, hash.digest()))
}

/// The XXH3 of the first `size` bytes, read back from the drive rather than from memory
pub fn read_back(file: &mut File, size: u64, progress: Progress) -> io::Result<u64> {
    platform::drop_cache(file);
    file.seek(SeekFrom::Start(0))?;
    let mut buf = vec![0; CHUNK];
    let mut hash = Xxh3Default::new();
    let mut done = 0;
    while done < size {
        let want = CHUNK.min((size - done) as usize);
        let n = read_chunk(file, &mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the drive ends too early"));
        }
        hash.update(&buf[..n]);
        done += n as u64;
        if !progress(done) {
            return Err(cancelled());
        }
    }
    Ok(hash.digest())
}

/// Returns the hash of what was written
fn check(expected: Option<&str>, written: u64, read: u64) -> Result<String, String> {
    if written != read {
        return Err("What the drive holds differs from what was written: the drive may be failing".into());
    }
    let written = format!("{written:016x}");
    match expected {
        Some(e) if written != e => Err("The package file is damaged (its checksum changed): rebuild it".into()),
        _ => Ok(written),
    }
}

/// Writes the cart over the whole drive, opened by `open_for_flash`, and checks it. `expected` is the
/// recipe's hash. `progress` gets the fraction done (0 to 1). Returns the cart's hash
pub fn flash(cart: &Path, mut device: File, device_size: u64, expected: Option<&str>,
             progress: &mut dyn FnMut(f32) -> bool) -> Result<String, String> {
    let mut src = File::open(cart).map_err(|e| format!("{}: {}", cart.display(), e))?;
    let size = src.metadata().map_err(|e| e.to_string())?.len();
    if size > device_size {
        return Err(format!("The package ({}) is larger than the drive ({})", size_text(size), size_text(device_size)));
    }
    let total = size.max(1) as f32;
    // a partition table's backup at the end of the drive would describe what's gone
    const END: u64 = 1 << 20;
    if device_size >= size + END {
        device.seek(SeekFrom::Start(device_size - END))
            .and_then(|_| device.write_all(&vec![0; END as usize]))
            .and_then(|_| device.seek(SeekFrom::Start(0)))
            .map_err(|e| format!("Writing failed: {e}"))?;
    }
    let (written, hash) = write_synced(&mut src, &mut device, &mut |n| progress(n as f32 / total * 0.7))
        .map_err(|e| message("Writing failed", e))?;
    let read = read_back(&mut device, written, &mut |n| progress(0.7 + n as f32 / total * 0.3))
        .map_err(|e| message("Checking failed", e))?;
    check(expected, hash, read)
}

fn message(what: &str, e: io::Error) -> String {
    if e.kind() == io::ErrorKind::Interrupted { "Cancelled".into() } else { format!("{what}: {e}") }
}

/// Where carts and runtimes are put on a drive: its root, or kazeta/content and kazeta/runtimes if it
/// has a kazeta/content directory
pub fn folders(root: &Path) -> (PathBuf, PathBuf) {
    let content = root.join("kazeta/content");
    if content.is_dir() { (content, root.join("kazeta/runtimes")) } else { (root.into(), root.into()) }
}

/// Copies a file into a folder of the drive, checking it. It gets its name once complete, so Kazeta
/// never sees half a cart. Returns its path and hash
pub fn copy(file: &Path, dir: &Path, expected: Option<&str>, progress: &mut dyn FnMut(f32) -> bool) -> Result<(PathBuf, String), String> {
    let name = file.file_name().ok_or("not a file")?;
    let mut src = File::open(file).map_err(|e| format!("{}: {}", file.display(), e))?;
    let total = src.metadata().map_err(|e| e.to_string())?.len().max(1) as f32;
    fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {}", dir.display(), e))?;
    let dst = dir.join(name);
    let mut part = dst.clone().into_os_string();
    part.push(".part");
    let part = PathBuf::from(part);
    let result = (|| {
        let mut out = File::options().read(true).write(true).create(true).truncate(true).open(&part)
            .map_err(|e| format!("Can't write {}: {}", part.display(), e))?;
        let (written, hash) = write_synced(&mut src, &mut out, &mut |n| progress(n as f32 / total * 0.7))
            .map_err(|e| message("Copying failed", e))?;
        let read = read_back(&mut out, written, &mut |n| progress(0.7 + n as f32 / total * 0.3))
            .map_err(|e| message("Checking failed", e))?;
        let hash = check(expected, hash, read)?;
        drop(out);
        fs::rename(&part, &dst).map_err(|e| format!("Can't write {}: {}", dst.display(), e))?;
        platform::sync_dir(dir);
        Ok((dst, hash))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

/// The UUID of the EROFS image (a cart or runtime) that `file` starts with, None if it isn't one
pub fn image_uuid(file: &mut File) -> Option<String> {
    image_size(file).ok()??;
    let mut uuid = [0; 16];
    file.seek(SeekFrom::Start(1024 + 48)).ok()?;
    file.read_exact(&mut uuid).ok()?;
    Some(uuid::Uuid::from_bytes(uuid).to_string())
}

/// The size of the EROFS image (a cart or runtime) that `file` starts with, from its superblock. None
/// if it isn't one
pub fn image_size(file: &mut File) -> io::Result<Option<u64>> {
    let mut sb = [0; 128];
    file.seek(SeekFrom::Start(1024))?;
    if read_chunk(file, &mut sb)? < sb.len() {
        return Ok(None);
    }
    let number = |at: usize| u32::from_le_bytes([sb[at], sb[at + 1], sb[at + 2], sb[at + 3]]);
    let block_bits = sb[12];
    Ok((number(0) == 0xe0f5_e1e2 && (9..=16).contains(&block_bits)).then(|| (number(36) as u64) << block_bits))
}

/// The carts and runtimes on a drive, in the places Kazeta looks for them: its root and
/// kazeta/content, with their immediate subdirectories, and kazeta/runtimes
pub fn carts_on(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = BTreeSet::new();
    let mut dirs = vec![(root.to_path_buf(), 1), (root.join("kazeta/content"), 1), (root.join("kazeta/runtimes"), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            // lost+found and the like; anything else is a problem of the drive's
            Err(e) if dir != root && matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
            // the trash, and what macOS leaves next to files (._game.kzp)
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                if depth > 0 {
                    dirs.push((path, depth - 1));
                }
            } else if name.ends_with(".kzp") || name.ends_with(".kzr") {
                found.insert(path);
            }
        }
    }
    Ok(found.into_iter().collect())
}

/// FAT32's largest file; the other file systems have no limit that matters here
pub fn max_file_size(fs: &str) -> Option<u64> {
    matches!(fs.to_lowercase().as_str(), "vfat" | "fat32" | "fat").then_some(u32::MAX as u64)
}

/// Whether Kazeta can take a file with this name for `runtime`
pub fn is_runtime(file: &str, runtime: &str) -> bool {
    file.strip_suffix(".kzr").and_then(|n| n.strip_prefix(runtime)).is_some_and(|v| v.is_empty() || v.starts_with('-'))
}

/// The runtime files in `dir` that Kazeta takes for `runtime`: its exact name, or any version of it
/// (Kazeta only uses that when there's one)
pub fn runtimes_in(dir: &Path, runtime: &str) -> Vec<PathBuf> {
    for name in [runtime.to_string(), format!("{runtime}.kzr")] {
        if dir.join(&name).is_file() {
            return vec![dir.join(name)];
        }
    }
    let mut found: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.is_file() && p.file_name().and_then(|n| n.to_str())
            .is_some_and(|n| is_runtime(n, runtime)))
        .collect();
    found.sort_by_key(|p| version(p));
    found
}

/// The files on a drive that Kazeta can take for `runtime`, from the first place that has any
pub fn runtimes_on(root: &Path, runtime: &str) -> Vec<PathBuf> {
    ["kazeta/content", "kazeta/runtimes", ""].iter().map(|d| runtimes_in(&root.join(d), runtime)).find(|r| !r.is_empty()).unwrap_or_default()
}

/// The numbers in a file name, so 3.10 comes after 3.9
pub fn version(path: &Path) -> Vec<u64> {
    let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    name.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-{name}", std::process::id()));
            fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn cart(dir: &Dir, size: usize) -> (PathBuf, Vec<u8>, String) {
        let data: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
        let path = dir.0.join("game_12345.kzp");
        fs::write(&path, &data).unwrap();
        let hash = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&data));
        (path, data, hash)
    }

    fn device(dir: &Dir, size: u64) -> (PathBuf, File) {
        let path = dir.0.join("device");
        fs::write(&path, vec![0xaa; size as usize]).unwrap();
        (path.clone(), File::options().read(true).write(true).open(path).unwrap())
    }

    #[test]
    fn flashes_and_checks() {
        let dir = Dir::new("flash");
        let (path, data, hash) = cart(&dir, 9_000_000);
        let (dev_path, dev) = device(&dir, 12_000_000);
        let mut last = 0.0;
        flash(&path, dev, 12_000_000, Some(&hash), &mut |p| { assert!(p >= last); last = p; true }).unwrap();
        assert_eq!(last, 1.0);
        let dev = fs::read(&dev_path).unwrap();
        assert_eq!(dev.len(), 12_000_000);
        assert!(dev[..data.len()] == data[..]);
        assert!(dev[12_000_000 - (1 << 20)..].iter().all(|b| *b == 0));
        assert_eq!(dev[data.len()], 0xaa);
    }

    #[test]
    fn refuses_a_small_drive() {
        let dir = Dir::new("small");
        let (path, _, _) = cart(&dir, 5000);
        let (dev_path, dev) = device(&dir, 4000);
        assert!(flash(&path, dev, 4000, None, &mut |_| true).unwrap_err().contains("larger"));
        assert!(fs::read(dev_path).unwrap().iter().all(|b| *b == 0xaa));
    }

    #[test]
    fn copies_whole_files_only() {
        let dir = Dir::new("copy");
        let (path, data, hash) = cart(&dir, 5_000_000);
        let to = dir.0.join("kazeta/content");
        assert_eq!(copy(&path, &to, Some(&hash), &mut |_| false).unwrap_err(), "Cancelled");
        assert!(copy(&path, &to, Some("0000000000000000"), &mut |_| true).unwrap_err().contains("damaged"));
        assert_eq!(fs::read_dir(&to).unwrap().count(), 0);
        let (out, copied) = copy(&path, &to, Some(&hash), &mut |_| true).unwrap();
        assert_eq!(copied, hash);
        assert!(fs::read(out).unwrap() == data);
        assert_eq!(fs::read_dir(&to).unwrap().count(), 1);
    }

    #[test]
    fn uses_the_drives_folders() {
        let dir = Dir::new("folders");
        let root = &dir.0;
        assert_eq!(folders(root), (root.clone(), root.clone()));
        fs::create_dir_all(root.join("kazeta/runtimes")).unwrap();
        assert_eq!(folders(root), (root.clone(), root.clone()));
        fs::remove_dir(root.join("kazeta/runtimes")).unwrap();
        fs::create_dir(root.join("kazeta/content")).unwrap();
        let (content, runtimes) = folders(root);
        assert_eq!((&content, &runtimes), (&root.join("kazeta/content"), &root.join("kazeta/runtimes")));
        // a missing runtimes directory is made when copying
        let (path, _, hash) = cart(&dir, 5000);
        assert_eq!(copy(&path, &runtimes, Some(&hash), &mut |_| true).unwrap().0, runtimes.join("game_12345.kzp"));
    }

    #[test]
    fn finds_runtimes() {
        let dir = Dir::new("runtimes");
        for f in ["windows-3.9.kzr", "windows-3.10.kzr", "windowsx-9.kzr", "megadrive-1.1.kzr", "windows-4.txt"] {
            fs::write(dir.0.join(f), "").unwrap();
        }
        let found = runtimes_in(&dir.0, "windows");
        assert_eq!(found.last().unwrap(), &dir.0.join("windows-3.10.kzr"));
        assert_eq!(found.len(), 2);
        assert_eq!(runtimes_in(&dir.0, "megadrive-1.1").len(), 1);
        assert!(runtimes_in(&dir.0, "nes").is_empty());
        assert!(is_runtime("windows-3.9.kzr", "windows") && is_runtime("windows-3.9.kzr", "windows-3.9"));
        assert!(!is_runtime("windowsx-9.kzr", "windows") && !is_runtime("windows-4.txt", "windows"));
    }
}
