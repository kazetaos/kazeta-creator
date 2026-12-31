//! Drives on systems without a module of their own (Windows): mounted removable volumes, to copy
//! carts to. Writing over a whole drive needs an implementation of `open_for_flash`: on Windows,
//! locking and dismounting its volumes and opening \\.\PhysicalDriveN as an administrator

use std::fs::File;
use std::path::{Path, PathBuf};

use super::{Burner, Disc, Drive, MountedDisc, Volume};

pub fn drives() -> Result<Vec<Drive>, String> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    Ok(disks.list().iter().filter(|d| d.is_removable()).map(|d| {
        let mount = d.mount_point().to_path_buf();
        let id = mount.display().to_string();
        let label = d.name().to_string_lossy().into_owned();
        Drive {
            id: id.clone(),
            name: if label.is_empty() { id.clone() } else { label.clone() },
            device: id.clone(),
            size: d.total_space(),
            volumes: vec![Volume {
                id,
                // TODO: the volume serial number; what's written isn't recorded without one
                uuid: String::new(),
                label,
                fs: d.file_system().to_string_lossy().into_owned(),
                size: d.total_space(),
                free: Some(d.available_space()),
                mount: Some(mount),
            }],
        }
    }).collect())
}

pub fn mount(volume: &Volume) -> Result<PathBuf, String> {
    volume.mount.clone().ok_or_else(|| "The drive isn't mounted".into())
}

/// Files are flushed to the drive when copied, so it can be removed
pub fn eject(_drive: &Drive) -> Result<(), String> {
    Ok(())
}

pub fn open_for_flash(_drive: &Drive) -> Result<File, String> {
    Err("Writing over a whole drive isn't supported on this system yet".into())
}

pub fn open_for_read(_drive: &Drive, _volume: &Volume) -> Result<File, String> {
    Err("Checking a flashed drive isn't supported on this system yet".into())
}

/// TODO: on Windows, the drives that are DRIVE_CDROM, whose image is read from \\\\.\\D:
pub fn discs() -> Result<Option<Vec<Disc>>, String> {
    Err("Reading games from their disc isn't supported on this system yet".into())
}

pub fn mount_disc(disc: &Disc) -> Result<Option<MountedDisc>, String> {
    Ok(disc.mount.clone().map(|path| MountedDisc { path, unmount: None }))
}

pub fn unmount_disc(_volume: &str) {}

pub fn open_disc(disc: &Disc) -> Result<File, String> {
    File::open(&disc.device).map_err(|e| format!("Can't read {}: {e}", disc.device.display()))
}

pub fn burners() -> Result<Option<Vec<Burner>>, String> {
    Ok(None)
}

pub fn free_disc(_disc: &Burner) -> Result<(), String> {
    Err("Burning discs isn't supported on this system yet".into())
}

pub fn eject_disc(_disc: &Burner) -> Result<(), String> {
    Ok(())
}

pub fn drop_cache(_file: &File) {}

pub fn sync_dir(_dir: &Path) {}
