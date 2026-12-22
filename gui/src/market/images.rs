//! Project images: downloaded once, kept on disk for a week, shown as small thumbnails.

use std::{
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use image::{ImageReader, Limits, imageops::FilterType};
use sha2::{Digest, Sha256};
use slint::{Rgba8Pixel, SharedPixelBuffer};

use super::{
    api::{ApiResult, invalid},
    http,
};

const THUMBNAIL: u32 = 96;
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
const DISK_LIMIT: u64 = 64 * 1024 * 1024;

/// Pixels that can move between threads; the window makes its image from them.
pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

fn cache_dir() -> Option<PathBuf> {
    Some(crate::config::path()?.parent()?.join("cache").join("images"))
}

/// First frame of a PNG, JPEG, GIF, BMP or WebP, at most 96 pixels wide and high.
fn decode(bytes: &[u8]) -> Result<Pixels, String> {
    let mut reader = ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let mut img = reader.decode().map_err(|e| e.to_string())?;
    if img.width() > THUMBNAIL || img.height() > THUMBNAIL {
        img = img.resize(THUMBNAIL, THUMBNAIL, FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    Ok(Pixels::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
}

fn download(url: &str) -> ApiResult<Vec<u8>> {
    let agent = http::agent(Duration::from_secs(10), Duration::from_secs(25));
    let response = http::get_following(&agent, url, "image/png,image/jpeg,image/webp,image/gif,image/bmp")?;
    let mut bytes = Vec::new();
    if response.into_body().into_reader().take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_BYTES {
        return invalid("image unavailable or too large");
    }
    Ok(bytes)
}

/// From disk when recent, else from the site; an old copy is better than none.
pub fn load(url: &str) -> Option<Pixels> {
    let file = cache_dir().map(|d| d.join(format!("{}.img", hex::encode(Sha256::digest(url.as_bytes())))));
    let cached = file.as_ref().and_then(|f| std::fs::read(f).ok()).and_then(|b| decode(&b).ok());
    let fresh = file.as_ref().and_then(|f| f.metadata().ok()?.modified().ok()?.elapsed().ok()).is_some_and(|age| age < MAX_AGE);
    if fresh && cached.is_some() {
        return cached;
    }
    let Some((bytes, img)) = download(url).ok().and_then(|b| decode(&b).ok().map(|i| (b, i))) else { return cached };
    if let Some(f) = file
        && let Some(dir) = f.parent()
        && std::fs::create_dir_all(dir).is_ok()
    {
        let _ = std::fs::write(&f, bytes);
        trim(dir, DISK_LIMIT);
    }
    Some(img)
}

/// Drop the oldest images once they take more than `limit` bytes.
fn trim(dir: &Path, limit: u64) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "img"))
        .filter_map(|e| e.metadata().ok().map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), e.path())))
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, size, path) in files {
        if total <= limit {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= size;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_shrinks() {
        let img = image::RgbaImage::from_pixel(300, 150, image::Rgba([1, 2, 3, 255]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let p = decode(bytes.get_ref()).unwrap();
        assert_eq!((p.width(), p.height()), (96, 48));
        assert!(decode(b"<svg/>").is_err());
    }

    #[test]
    fn trims_only_its_own_files() {
        let dir = tempfile::tempdir().unwrap();
        for n in ["a.img", "b.img", "keep.txt"] {
            std::fs::write(dir.path().join(n), [0; 10]).unwrap();
        }
        trim(dir.path(), 10);
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.len() == 2 && left.iter().any(|n| n == "keep.txt"));
    }
}
