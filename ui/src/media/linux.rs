//! Drives through UDisks2, which asks for the user's password when needed: the UI itself never runs
//! as root.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs::File;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use zbus::blocking::{Connection, Proxy, connection, fdo::ObjectManagerProxy};
use zbus::zvariant::{OwnedValue, Value};

use super::{Burner, Disc, Drive, MountedDisc, Volume, disc_kind};

const SERVICE: &str = "org.freedesktop.UDisks2";
const ROOT: &str = "/org/freedesktop/UDisks2";
/// Where removable media gets mounted; a drive with anything mounted elsewhere is left alone
const MEDIA_DIRS: [&str; 3] = ["/run/media", "/media", "/mnt"];

type Props = HashMap<String, OwnedValue>;
/// {object path: {interface: {property: value}}}
type Objects = HashMap<String, HashMap<String, Props>>;

fn connect() -> Result<Connection, String> {
    // password dialogs and slow drives take their time
    connection::Builder::system().and_then(|b| b.method_timeout(Duration::from_secs(300)).build())
        .map_err(|e| format!("can't connect to the system bus: {e}"))
}

fn objects(bus: &Connection) -> Result<Objects, String> {
    let fail = |e: String| format!("can't list drives (is udisks2 installed?): {e}");
    let manager = ObjectManagerProxy::builder(bus).destination(SERVICE).and_then(|b| b.path(ROOT))
        .and_then(|b| b.build()).map_err(|e| fail(e.to_string()))?;
    let all = manager.get_managed_objects().map_err(|e| fail(e.to_string()))?;
    Ok(all.into_iter().map(|(path, interfaces)| {
        let interfaces = interfaces.into_iter()
            .map(|(name, props)| {
                let name = name.as_str().trim_start_matches("org.freedesktop.UDisks2.").to_string();
                (name, props.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
            }).collect();
        (path.to_string(), interfaces)
    }).collect())
}

fn flag(p: &Props, key: &str) -> bool {
    matches!(p.get(key).map(|v| &**v), Some(Value::Bool(true)))
}

fn number(p: &Props, key: &str) -> u64 {
    match p.get(key).map(|v| &**v) {
        Some(Value::U64(n)) => *n,
        _ => 0,
    }
}

/// A string or object path property
fn text(p: &Props, key: &str) -> String {
    match p.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => s.to_string(),
        Some(Value::ObjectPath(s)) => s.to_string(),
        _ => String::new(),
    }
}

/// A path as UDisks2 gives it: bytes ending with a zero
fn path_of(v: &Value) -> Option<PathBuf> {
    let Value::Array(a) = v else { return None };
    let bytes: Vec<u8> = a.iter().filter_map(|b| match b { Value::U8(b) => Some(*b), _ => None })
        .take_while(|b| *b != 0).collect();
    (!bytes.is_empty()).then(|| PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

fn mounts(filesystem: &Props) -> Vec<PathBuf> {
    match filesystem.get("MountPoints").map(|v| &**v) {
        Some(Value::Array(a)) => a.iter().filter_map(path_of).collect(),
        _ => Vec::new(),
    }
}

fn free_space(path: &Path) -> Option<u64> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // (the fields' types differ between architectures)
    #[allow(clippy::unnecessary_cast)]
    (unsafe { libc::statvfs(path.as_ptr(), &mut st) } == 0).then(|| st.f_bavail as u64 * st.f_frsize as u64)
}

/// Built-in card readers show SD cards and soldered eMMC storage the same way, except here
fn is_sd_card(device: &str) -> bool {
    let name = device.trim_start_matches("/dev/");
    std::fs::read_to_string(format!("/sys/block/{name}/device/type")).is_ok_and(|t| t.trim() == "SD")
}

pub fn drives() -> Result<Vec<Drive>, String> {
    Ok(find_drives(&objects(&connect()?)?, &is_sd_card))
}

fn find_drives(objects: &Objects, is_sd_card: &dyn Fn(&str) -> bool) -> Vec<Drive> {
    let mut out: Vec<Drive> = objects.iter()
        .filter_map(|(path, interfaces)| find_drive(objects, path, interfaces, is_sd_card)).collect();
    out.sort_by(|a, b| a.device.cmp(&b.device));
    out
}

/// The external, writable drive whose whole-disk block device is `path`
fn find_drive(objects: &Objects, path: &str, interfaces: &HashMap<String, Props>,
              is_sd_card: &dyn Fn(&str) -> bool) -> Option<Drive> {
    let block = interfaces.get("Block")?;
    let drive_path = text(block, "Drive");
    let drive = objects.get(&drive_path)?.get("Drive")?;
    let device = block.get("Device").and_then(|v| path_of(v))?.display().to_string();
    let external = match text(drive, "ConnectionBus").as_str() {
        "usb" | "ieee1394" => true,
        "sdio" => is_sd_card(&device),
        _ => flag(drive, "MediaRemovable") || flag(drive, "Removable"),
    };
    let size = number(block, "Size");
    if interfaces.contains_key("Partition") || !external || size == 0
        || flag(block, "HintSystem") || flag(block, "ReadOnly") || flag(drive, "Optical") {
        return None;
    }
    let mut volumes = Vec::new();
    for (p, i) in objects {
        let (Some(b), Some(fs)) = (i.get("Block"), i.get("Filesystem")) else {
            // part of the system: swap, LVM, or a volume opened from an encrypted partition
            continue;
        };
        // a file system in an encrypted partition belongs to the drive too
        let backing = text(b, "CryptoBackingDevice");
        let on_drive = text(b, "Drive") == drive_path
            || objects.get(&backing).and_then(|i| i.get("Block")).is_some_and(|b| text(b, "Drive") == drive_path);
        if !on_drive {
            continue;
        }
        let mounts = mounts(fs);
        if mounts.iter().any(|m| !MEDIA_DIRS.iter().any(|d| m.starts_with(d))) {
            return None; // the system runs from it, or was set up to use it
        }
        let mount = mounts.into_iter().next();
        volumes.push(Volume {
            id: p.clone(),
            uuid: text(b, "IdUUID"),
            label: text(b, "IdLabel"),
            fs: text(b, "IdType"),
            size: number(b, "Size"),
            free: mount.as_deref().and_then(free_space),
            mount,
        });
    }
    volumes.sort_by(|a, b| a.id.cmp(&b.id));
    let name = format!("{} {}", text(drive, "Vendor"), text(drive, "Model"));
    let name = name.trim();
    Some(Drive {
        id: format!("{path} {drive_path} {} {size}", number(drive, "TimeMediaDetected")),
        name: if name.is_empty() { "Card or drive".into() } else { name.into() },
        device,
        size,
        volumes,
    })
}

/// The discs in CD and DVD drives, None if there's no drive
pub fn discs() -> Result<Option<Vec<Disc>>, String> {
    Ok(find_discs(&objects(&connect()?)?))
}

fn has_drive_for(objects: &Objects, media: impl Fn(&str) -> bool) -> bool {
    objects.values().filter_map(|i| i.get("Drive")).any(|d| match d.get("MediaCompatibility").map(|v| &**v) {
        Some(Value::Array(a)) => a.iter().any(|m| matches!(m, Value::Str(m) if media(m.as_str()))),
        _ => false,
    })
}

fn find_discs(objects: &Objects) -> Option<Vec<Disc>> {
    if !objects.values().filter_map(|i| i.get("Drive")).any(|d| flag(d, "Optical")) && !has_drive_for(objects, |m| m.starts_with("optical")) {
        return None;
    }
    let mut out: Vec<Disc> = objects.iter().filter_map(|(path, interfaces)| {
        let block = interfaces.get("Block")?;
        let drive_path = text(block, "Drive");
        let drive = objects.get(&drive_path)?.get("Drive")?;
        if !flag(drive, "Optical") || flag(drive, "OpticalBlank") || number(block, "Size") == 0 || interfaces.contains_key("Partition") {
            return None;
        }
        let filesystem = interfaces.get("Filesystem");
        Some(Disc {
            // (its file system is found a moment after the disc)
            id: format!("{path} {} {} {} {}", number(drive, "TimeMediaDetected"), number(block, "Size"), text(block, "IdLabel"), filesystem.is_some()),
            name: format!("{} {}", text(drive, "Vendor"), text(drive, "Model")).trim().into(),
            device: block.get("Device").and_then(|v| path_of(v))?,
            label: text(block, "IdLabel"),
            volume: filesystem.map(|_| path.clone()),
            mount: filesystem.and_then(|f| mounts(f).into_iter().next()),
        })
    }).collect();
    out.sort_by(|a, b| a.device.cmp(&b.device));
    Some(out)
}

/// The discs that can be burned, None if there's no drive that burns any
pub fn burners() -> Result<Option<Vec<Burner>>, String> {
    Ok(find_burners(&objects(&connect()?)?))
}

fn find_burners(objects: &Objects) -> Option<Vec<Burner>> {
    let mut out: Vec<Burner> = objects.iter().filter_map(|(path, interfaces)| {
        let block = interfaces.get("Block")?;
        let drive_path = text(block, "Drive");
        let drive = objects.get(&drive_path)?.get("Drive")?;
        let kind = disc_kind(&text(drive, "Media"))?;
        let blank = flag(drive, "OpticalBlank");
        if interfaces.contains_key("Partition") || !(blank || kind.rewritable) {
            return None;
        }
        Some(Burner {
            id: format!("{path} {drive_path} {} {blank}", number(drive, "TimeMediaDetected")),
            name: format!("{} {}", text(drive, "Vendor"), text(drive, "Model")).trim().into(),
            device: block.get("Device").and_then(|v| path_of(v))?,
            kind,
            blank,
            label: text(block, "IdLabel"),
            uuid: text(block, "IdUUID"),
        })
    }).collect();
    out.sort_by(|a, b| a.device.cmp(&b.device));
    (!out.is_empty() || has_drive_for(objects, |m| disc_kind(m).is_some())).then_some(out)
}

/// Unmounts a disc to burn it, if it's still the one that was chosen
pub fn free_disc(disc: &Burner) -> Result<(), String> {
    let bus = connect()?;
    let objects = objects(&bus)?;
    if !find_burners(&objects).is_some_and(|b| b.iter().any(|b| b.id == disc.id)) {
        return Err(format!("The disc in {} was removed or changed since it was chosen", disc.name));
    }
    let block = disc.id.split(' ').next().unwrap_or_default();
    if objects.get(block).and_then(|i| i.get("Filesystem")).is_some_and(|f| !mounts(f).is_empty()) {
        call(&bus, block, "Filesystem", "Unmount", &(Options::new(),)).map_err(|e| format!("Can't unmount the disc: {e}"))?;
    }
    Ok(())
}

pub fn eject_disc(disc: &Burner) -> Result<(), String> {
    call(&connect()?, disc.id.split(' ').nth(1).unwrap_or_default(), "Drive", "Eject", &(Options::new(),)).map(drop)
}

/// The disc's files, None if it has no file system this computer can read
pub fn mount_disc(disc: &Disc) -> Result<Option<MountedDisc>, String> {
    let Some(volume) = &disc.volume else { return Ok(None) };
    if let Some(path) = &disc.mount {
        return Ok(Some(MountedDisc { path: path.clone(), unmount: None }));
    }
    let reply = call(&connect()?, volume, "Filesystem", "Mount", &(Options::new(),)).map_err(|e| format!("Can't mount the disc: {e}"))?;
    let path = reply.body().deserialize::<String>().map_err(|e| e.to_string())?;
    Ok(Some(MountedDisc { path: path.into(), unmount: Some(volume.clone()) }))
}

pub fn unmount_disc(volume: &str) {
    let _ = connect().and_then(|bus| call(&bus, volume, "Filesystem", "Unmount", &(Options::new(),)));
}

/// Opens a whole disc to read it. The user at the computer usually can; UDisks2 asks for the password else
pub fn open_disc(disc: &Disc) -> Result<File, String> {
    if let Ok(file) = File::open(&disc.device) {
        return Ok(file);
    }
    let fail = |e: String| format!("Can't open {}: {e}", disc.device.display());
    let block = disc.id.split(' ').next().unwrap_or_default();
    let reply = call(&connect()?, block, "Block", "OpenDevice", &("r", Options::new())).map_err(fail)?;
    let fd: zbus::zvariant::OwnedFd = reply.body().deserialize().map_err(|e| fail(e.to_string()))?;
    Ok(File::from(OwnedFd::from(fd)))
}

fn call(bus: &Connection, path: &str, interface: &str, method: &str,
            body: &(impl serde::Serialize + zbus::zvariant::DynamicType)) -> Result<zbus::Message, String> {
    let interface = format!("org.freedesktop.UDisks2.{interface}");
    Proxy::new(bus, SERVICE, path.to_string(), interface)
        .and_then(|p| p.call_method(method, body))
        .map_err(|e| match e {
            zbus::Error::MethodError(_, Some(text), _) => text,
            e => e.to_string(),
        })
}

type Options<'a> = HashMap<&'a str, Value<'a>>;

pub fn mount(volume: &Volume) -> Result<PathBuf, String> {
    if let Some(m) = &volume.mount {
        return Ok(m.clone());
    }
    let reply = call(&connect()?, &volume.id, "Filesystem", "Mount", &(Options::new(),))
        .map_err(|e| format!("Can't mount the drive: {e}"))?;
    reply.body().deserialize::<String>().map(PathBuf::from).map_err(|e| e.to_string())
}

/// The drive as it is now, if it's still the one that was chosen
fn current(bus: &Connection, drive: &Drive) -> Result<Drive, String> {
    find_drives(&objects(bus)?, &is_sd_card).into_iter().find(|d| d.id == drive.id)
        .ok_or_else(|| format!("{} was removed or changed since it was chosen", drive.name))
}

fn unmount_all(bus: &Connection, drive: &Drive) -> Result<(), String> {
    for v in drive.volumes.iter().filter(|v| v.mount.is_some()) {
        call(bus, &v.id, "Filesystem", "Unmount", &(Options::new(),))
            .map_err(|e| format!("Can't unmount the drive: {e}"))?;
    }
    Ok(())
}

/// Unmounts the drive's file systems, so it can be removed
pub fn eject(drive: &Drive) -> Result<(), String> {
    let bus = connect()?;
    unmount_all(&bus, &current(&bus, drive)?)
}

pub fn open_for_flash(drive: &Drive) -> Result<File, String> {
    let bus = connect()?;
    let now = current(&bus, drive)?;
    unmount_all(&bus, &now)?;
    let block = drive.id.split(' ').next().unwrap_or_default();
    // O_EXCL: the kernel refuses while any part of the drive is in use (mounted, swap, encryption, ...)
    let options = Options::from([("flags", Value::I32(libc::O_EXCL))]);
    open(&bus, drive, block, "rw", options)
}

/// Opens a volume's device to read it, which can stay mounted
pub fn open_for_read(drive: &Drive, volume: &Volume) -> Result<File, String> {
    let bus = connect()?;
    current(&bus, drive)?;
    open(&bus, drive, &volume.id, "r", Options::new())
}

fn open(bus: &Connection, drive: &Drive, block: &str, mode: &str, options: Options) -> Result<File, String> {
    let reply = call(bus, block, "Block", "OpenDevice", &(mode, options))
        .map_err(|e| format!("Can't open {}: {}", drive.device, e))?;
    let fd: zbus::zvariant::OwnedFd = reply.body().deserialize().map_err(|e| e.to_string())?;
    // the drive may have been swapped while the password was asked for
    current(bus, drive)?;
    Ok(File::from(OwnedFd::from(fd)))
}

/// Makes later reads come from the drive
pub fn drop_cache(file: &File) {
    unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
}

pub fn sync_dir(dir: &Path) {
    let _ = File::open(dir).and_then(|d| d.sync_all());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(list: &[(&str, Value<'static>)]) -> Props {
        list.iter().map(|(k, v)| (k.to_string(), v.try_to_owned().unwrap())).collect()
    }

    fn bytes(s: &str) -> Vec<u8> {
        s.bytes().chain([0]).collect()
    }

    /// A drive with one partition: (name, bus, system, mount point)
    fn add(objects: &mut Objects, name: &str, bus: &'static str, system: bool, mount: Option<&str>) {
        let drive = format!("/d/{name}");
        let block = |dev: &str| props(&[
            ("Drive", Value::from(drive.clone())),
            ("Device", Value::from(bytes(&format!("/dev/{dev}")))),
            ("Size", Value::U64(1000)),
            ("HintSystem", Value::Bool(system)),
            ("IdType", Value::from("ext4")),
        ]);
        objects.insert(drive.clone(), HashMap::from([("Drive".into(), props(&[
            ("ConnectionBus", Value::from(bus)), ("Model", Value::from("Stick")), ("TimeMediaDetected", Value::U64(7)),
        ]))]));
        objects.insert(format!("/b/{name}"), HashMap::from([("Block".into(), block(name))]));
        let points: Vec<Vec<u8>> = mount.iter().map(|m| bytes(m)).collect();
        objects.insert(format!("/b/{name}1"), HashMap::from([
            ("Block".into(), block(&format!("{name}1"))),
            ("Partition".into(), Props::new()),
            ("Filesystem".into(), props(&[("MountPoints", Value::from(points))])),
        ]));
    }

    fn found(objects: &Objects) -> Vec<String> {
        find_drives(objects, &|d| d == "/dev/mmcblk1").into_iter().map(|d| d.device).collect()
    }

    #[test]
    fn only_external_drives() {
        let mut o = Objects::new();
        add(&mut o, "nvme0n1", "", true, Some("/"));
        add(&mut o, "sda", "", false, None); // internal, not removable
        add(&mut o, "sdb", "usb", false, Some("/run/media/me/CARD"));
        add(&mut o, "sdc", "usb", false, Some("/home")); // the system uses it
        add(&mut o, "sdd", "usb", true, None);
        add(&mut o, "mmcblk0", "sdio", false, None); // eMMC
        add(&mut o, "mmcblk1", "sdio", false, None);
        assert_eq!(found(&o), ["/dev/mmcblk1", "/dev/sdb"]);
        let d = &find_drives(&o, &|_| false)[0];
        assert_eq!((d.name.as_str(), d.volumes.len()), ("Stick", 1));
        assert_eq!(d.volumes[0].mount.as_deref(), Some(Path::new("/run/media/me/CARD")));
        assert_eq!(d.id, "/b/sdb /d/sdb 7 1000");
    }

    #[test]
    fn finds_discs() {
        let mut o = Objects::new();
        add(&mut o, "sdb", "usb", false, None);
        assert_eq!(find_discs(&o), None);
        // an empty drive
        let formats = || Value::from(vec!["optical_cd", "optical_dvd"]);
        o.insert("/d/cd".into(), HashMap::from([("Drive".into(), props(&[("MediaCompatibility", formats())]))]));
        let block = |size| props(&[("Drive", Value::from("/d/cd")), ("Device", Value::from(bytes("/dev/sr0"))), ("Size", Value::U64(size)), ("IdLabel", Value::from("GAME"))]);
        o.insert("/b/sr0".into(), HashMap::from([("Block".into(), block(0))]));
        assert_eq!(find_discs(&o), Some(Vec::new()));

        o.insert("/d/cd".into(), HashMap::from([("Drive".into(), props(&[("MediaCompatibility", formats()), ("Optical", Value::Bool(true))]))]));
        let points = vec![bytes("/run/media/me/GAME")];
        o.insert("/b/sr0".into(), HashMap::from([("Block".into(), block(5000)), ("Filesystem".into(), props(&[("MountPoints", Value::from(points))]))]));
        let found = find_discs(&o).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].label.as_str(), found[0].device.as_path(), found[0].mount.as_deref()),
            ("GAME", Path::new("/dev/sr0"), Some(Path::new("/run/media/me/GAME"))));
        // it's never offered to write to
        assert_eq!(super::tests::found(&o), ["/dev/sdb"]);
    }

    #[test]
    fn finds_discs_to_burn() {
        let mut o = Objects::new();
        add(&mut o, "sdb", "usb", false, None);
        let mut put = |can: Vec<&'static str>, media: &'static str, blank| {
            o.insert("/d/cd".into(), HashMap::from([("Drive".into(), props(&[
                ("MediaCompatibility", Value::from(can)), ("Media", Value::from(media)), ("Optical", Value::Bool(!media.is_empty())),
                ("OpticalBlank", Value::Bool(blank)), ("Model", Value::from("Burner")), ("TimeMediaDetected", Value::U64(5)),
            ]))]));
            o.insert("/b/sr0".into(), HashMap::from([("Block".into(), props(&[
                ("Drive", Value::from("/d/cd")), ("Device", Value::from(bytes("/dev/sr0"))), ("IdUUID", Value::from("2026")),
            ]))]));
            find_burners(&o)
        };
        let can = || vec!["optical_cd", "optical_cd_r", "optical_dvd_plus_rw"];
        // a drive that only reads, and one without a disc
        assert_eq!(put(vec!["optical_cd", "optical_dvd"], "", false), None);
        assert_eq!(put(can(), "", false), Some(Vec::new()));
        // what can't be written any more, or never could
        assert_eq!(put(can(), "optical_cd_r", false), Some(Vec::new()));
        assert_eq!(put(can(), "optical_cd", false), Some(Vec::new()));
        let found = put(can(), "optical_cd_r", true).unwrap();
        assert_eq!((found[0].kind.name, found[0].blank, found[0].device.as_path(), found[0].id.as_str()), ("CD-R", true, Path::new("/dev/sr0"), "/b/sr0 /d/cd 5 true"));
        let found = put(can(), "optical_dvd_plus_rw", false).unwrap();
        assert_eq!((found[0].kind.name, found[0].blank, found[0].uuid.as_str()), ("DVD+RW", false, "2026"));
    }

    #[test]
    fn system_on_an_encrypted_usb_drive() {
        let mut o = Objects::new();
        add(&mut o, "sdb", "usb", false, None);
        o.insert("/b/dm0".into(), HashMap::from([
            ("Block".into(), props(&[("Drive", Value::from("/")), ("CryptoBackingDevice", Value::from("/b/sdb1"))])),
            ("Filesystem".into(), props(&[("MountPoints", Value::from(vec![bytes("/")]))])),
        ]));
        assert!(found(&o).is_empty());
    }
}
