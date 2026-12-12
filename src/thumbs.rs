//! Thumbnails (Organize view) and large previews (Captions view) of gallery
//! files, as JPEG bytes.
//!
//! Decoding a full-size photo from a network drive is slow, so results are
//! cached on this computer (the OS cache folder), never in the shared project.
//! A cache entry is keyed by the file's path, size and modification time, so
//! an edited or replaced file gets a fresh image.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageDecoder, ImageReader};

use crate::video::{self, Tools};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Size {
    /// Grid cards: shown at up to 180 points, so 360 pixels on a Retina screen.
    Thumb,
    /// The Captions view's large picture.
    Preview,
}

impl Size {
    fn max_side(self) -> u32 {
        match self {
            Size::Thumb => 360,
            Size::Preview => 2048,
        }
    }
}

/// Where cached images live, or `None` if the OS has no cache folder.
pub fn default_cache_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "Plakkard").map(|d| d.cache_dir().join("thumbs"))
}

/// A JPEG of `file` no larger than `size` on either side: from the cache in
/// `cache_dir` if there is one, otherwise made now (and cached).
pub async fn load(
    file: PathBuf,
    size: Size,
    cache_dir: Option<PathBuf>,
) -> Result<Vec<u8>, String> {
    let meta = tokio::fs::metadata(&file)
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "file is missing".to_string(),
            _ => e.to_string(),
        })?;
    let cached = cache_dir.map(|dir| dir.join(cache_name(&file, &meta, size)));
    if let Some(path) = &cached
        && let Ok(bytes) = tokio::fs::read(path).await
    {
        return Ok(bytes);
    }

    let jpeg = if is_video(&file) {
        let tools = Tools::find().map_err(|e| e.to_string())?;
        video::frame_jpeg(&tools, &file, size.max_side())
            .await
            .map_err(|e| e.to_string())?
    } else {
        let max = size.max_side();
        tokio::task::spawn_blocking(move || photo_jpeg(&file, max))
            .await
            .map_err(|e| e.to_string())??
    };

    if let Some(path) = cached {
        // Caching is best effort: a failure just means making it again next time.
        let _ = write_cache(&path, &jpeg).await;
    }
    Ok(jpeg)
}

fn is_video(file: &Path) -> bool {
    file.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
}

fn cache_name(file: &Path, meta: &std::fs::Metadata, size: Size) -> String {
    let mut h = DefaultHasher::new();
    file.hash(&mut h);
    meta.len().hash(&mut h);
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .hash(&mut h);
    size.hash(&mut h);
    format!("{:016x}.jpg", h.finish())
}

async fn write_cache(path: &Path, jpeg: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    // Write then rename, so a half-written file is never read as a cache hit.
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    tokio::fs::write(&tmp, jpeg).await?;
    tokio::fs::rename(&tmp, path).await
}

/// Decodes a photo, turns it upright (Exif orientation), shrinks it and
/// encodes it as JPEG.
fn photo_jpeg(file: &Path, max_side: u32) -> Result<Vec<u8>, String> {
    let mut decoder = ImageReader::open(file)
        .and_then(|r| r.with_guessed_format())
        .map_err(|e| e.to_string())?
        .into_decoder()
        .map_err(|e| e.to_string())?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    let img = if img.width().max(img.height()) > max_side {
        img.thumbnail(max_side, max_side)
    } else {
        img
    };
    let mut out = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&img.to_rgb8())
        .map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    fn write_jpeg(path: &Path, w: u32, h: u32) {
        let img = ImageBuffer::from_fn(w, h, |x, _| Rgb([(x % 256) as u8, 80, 160]));
        img.save(path).unwrap();
    }

    fn dimensions(jpeg: &[u8]) -> (u32, u32) {
        let img = image::load_from_memory(jpeg).unwrap();
        (img.width(), img.height())
    }

    #[tokio::test]
    async fn shrinks_photos_and_caches_them() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("a.jpg");
        write_jpeg(&photo, 1200, 800);
        let cache = dir.path().join("cache");

        let thumb = load(photo.clone(), Size::Thumb, Some(cache.clone()))
            .await
            .unwrap();
        assert_eq!(dimensions(&thumb), (360, 240));
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1);

        // Served from the cache even if the original can no longer be decoded…
        let cached = load(photo.clone(), Size::Thumb, Some(cache.clone()))
            .await
            .unwrap();
        assert_eq!(cached, thumb);

        // …until the file changes.
        write_jpeg(&photo, 600, 900);
        let changed = load(photo, Size::Thumb, Some(cache)).await.unwrap();
        assert_eq!(dimensions(&changed), (240, 360));
    }

    #[tokio::test]
    async fn small_photos_are_not_enlarged() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("small.jpg");
        write_jpeg(&photo, 200, 100);
        let preview = load(photo, Size::Preview, None).await.unwrap();
        assert_eq!(dimensions(&preview), (200, 100));
    }

    #[tokio::test]
    async fn missing_files_say_so() {
        let dir = tempfile::tempdir().unwrap();
        let err = load(dir.path().join("gone.jpg"), Size::Thumb, None)
            .await
            .unwrap_err();
        assert_eq!(err, "file is missing");
    }

    #[tokio::test]
    async fn video_thumbnail_is_a_frame() {
        let Some(tools) = crate::video::tests::tools_or_skip() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("clip.mp4");
        crate::video::tests::make_clip(&tools, &clip, &["-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .await;
        // The test clip is 320×240: smaller than a thumbnail, so kept as is.
        let thumb = load(clip, Size::Thumb, None).await.unwrap();
        assert_eq!(dimensions(&thumb), (320, 240));
    }
}
