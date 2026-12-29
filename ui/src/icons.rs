//! Game icons, from the recipes' icon sources: downloaded when first shown, then kept in the cache.

use std::collections::HashMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use eframe::egui;

use crate::command::lock;

/// The size of icons in carts. They're shown at a multiple of it, so that all their pixels are the same size
pub const SIZE: u32 = 32;
const MAX_BYTES: u64 = 8 << 20;

pub struct Icons {
    /// None while loading, or when there is none
    textures: HashMap<String, Option<egui::TextureHandle>>,
    wanted: mpsc::Sender<String>,
    loaded: mpsc::Receiver<(String, egui::ColorImage)>,
}

impl Icons {
    pub fn new(ctx: &egui::Context, cache: PathBuf) -> Icons {
        let (wanted, queue) = mpsc::channel::<String>();
        let (done, loaded) = mpsc::channel();
        let queue = Arc::new(Mutex::new(queue));
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build());
        for _ in 0..4 {
            let (queue, done, cache, ctx, agent) = (queue.clone(), done.clone(), cache.clone(), ctx.clone(), agent.clone());
            thread::spawn(move || loop {
                let Ok(url) = lock(&queue).recv() else { return };
                if let Some(image) = load(&agent, &cache, &url) {
                    if done.send((url, image)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        }
        Icons { textures: HashMap::new(), wanted, loaded }
    }

    /// Takes in the icons loaded since the last frame
    pub fn update(&mut self, ctx: &egui::Context) {
        while let Ok((url, image)) = self.loaded.try_recv() {
            let sharp = image.size[0] <= SIZE as usize;
            let options = if sharp { egui::TextureOptions::NEAREST } else { egui::TextureOptions::LINEAR };
            let texture = ctx.load_texture(&url, image, options);
            self.textures.insert(url, Some(texture));
        }
    }

    pub fn get(&mut self, url: &str) -> Option<egui::TextureId> {
        if !self.textures.contains_key(url) {
            self.textures.insert(url.to_string(), None);
            let _ = self.wanted.send(url.to_string());
        }
        self.textures[url].as_ref().map(|t| t.id())
    }
}

fn load(agent: &ureq::Agent, cache: &Path, url: &str) -> Option<egui::ColorImage> {
    let (url, member) = url.split_once('#').map_or((url, None), |(url, member)| (url, Some(member)));
    let file = cache.join(format!("{:016x}", xxhash_rust::xxh3::xxh3_64(url.as_bytes())));
    let bytes = fs::read(&file).ok().or_else(|| {
        let mut bytes = Vec::new();
        agent.get(url).call().ok()?.into_body().into_reader().take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
        let _ = fs::create_dir_all(cache).and_then(|_| fs::write(&file, &bytes));
        Some(bytes)
    })?;
    // a number is the layer of an .ico that the cart has, else it's a path in a zip file
    let layer = member.and_then(|m| m.parse().ok());
    let bytes = match member {
        Some(member) if layer.is_none() => unzip(&bytes, member)?,
        _ => bytes,
    };
    let image = decode_ico(&bytes, layer).or_else(|| decode(&bytes))?;
    // small icons are pixel art, or look like it: keep them sharp. Larger ones keep some of their detail
    let (size, filter) = if image.width().max(image.height()) <= SIZE {
        (SIZE, image::imageops::FilterType::Nearest)
    } else {
        (2 * SIZE, image::imageops::FilterType::Lanczos3)
    };
    let image = image.resize_exact(size, size, filter).into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}

fn unzip(bytes: &[u8], member: &str) -> Option<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut out = Vec::new();
    // (some name their files ./like this)
    let index = zip.file_names().position(|n| n.is_ok_and(|n| n.strip_prefix("./").unwrap_or(&n) == member))?;
    zip.by_index(index).ok()?.take(MAX_BYTES).read_to_end(&mut out).ok()?;
    Some(out)
}

fn decode(bytes: &[u8]) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    reader.decode().ok()
}

/// The given layer of an .ico, else the largest that can be read. The image crate only tries one, and refuses the
/// file if that one is a PNG without transparency or isn't as large as the file says, which is common
fn decode_ico(bytes: &[u8], layer: Option<usize>) -> Option<image::DynamicImage> {
    let count = u16::from_le_bytes(bytes.strip_prefix(&[0, 0, 1, 0])?.get(..2)?.try_into().ok()?);
    let mut entries: Vec<&[u8]> = bytes.get(6..)?.chunks_exact(16).take(count.into()).collect();
    let wanted = layer.and_then(|l| entries.get(l).copied());
    // a width of 0 is 256; then the most colors
    entries.sort_by_key(|e| std::cmp::Reverse((e[0].wrapping_sub(1), u16::from_le_bytes([e[6], e[7]]))));
    wanted.iter().chain(&entries).find_map(|entry| {
        let number = |at: usize| u32::from_le_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]]) as usize;
        let start = number(12);
        let layer = bytes.get(start..start.checked_add(number(8))?)?;
        if layer.starts_with(b"\x89PNG") {
            return decode(layer);
        }
        // an .ico of only this layer: its colors and offset (some files have nonsense for the colors)
        let mut ico = vec![0, 0, 1, 0, 1, 0];
        ico.extend_from_slice(&entry[..4]);
        ico.extend_from_slice(&[0; 4]);
        ico.extend_from_slice(&entry[8..12]);
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(layer);
        decode(&ico)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(size: u32) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image::RgbImage::new(size, size).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn ico(layers: &[(u8, &[u8])]) -> Vec<u8> {
        let mut out = vec![0, 0, 1, 0, layers.len() as u8, 0];
        let mut offset = 6 + 16 * layers.len();
        for (size, data) in layers {
            out.extend_from_slice(&[*size, *size, 0, 0, 1, 0, 32, 0]);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += data.len();
        }
        layers.iter().for_each(|l| out.extend_from_slice(l.1));
        out
    }

    #[test]
    fn reads_icons_the_image_crate_refuses() {
        let (small, large) = (png(32), png(128));
        // without transparency, and not the 256 pixels the entry says
        assert_eq!(decode_ico(&ico(&[(32, &small), (0, &large)]), None).unwrap().width(), 128);
        // the layer the recipe names, or the largest if there's no such layer
        assert_eq!(decode_ico(&ico(&[(32, &small), (0, &large)]), Some(0)).unwrap().width(), 32);
        assert_eq!(decode_ico(&ico(&[(32, &small), (0, &large)]), Some(2)).unwrap().width(), 128);
        // a damaged layer: the next one
        assert_eq!(decode_ico(&ico(&[(0, b"\x89PNG"), (32, &small)]), None).unwrap().width(), 32);
        assert!(decode_ico(&ico(&[(32, b"")]), None).is_none() && decode_ico(&small, None).is_none());
    }

    #[test]
    fn reads_zipped_icons() {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("./a/32.png", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(&png(32)).unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        assert_eq!(decode(&unzip(&bytes, "a/32.png").unwrap()).unwrap().width(), 32);
        assert!(unzip(&bytes, "b.png").is_none());
    }
}
