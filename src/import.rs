//! Importing assets from Immich into a project folder.
//! See DESIGN.md, "Adding assets from Immich" and "Converting photos → JPEG".
//!
//! - Photos: JPEG originals are copied byte-for-byte; anything else uses
//!   Immich's full-size JPEG rendition, checked for format and size.
//! - Videos: the original is downloaded to a local temp folder, converted to
//!   H.264/AAC MP4 there (see `video`), then copied into the project.
//!
//! Still to do: writing the original's capture date, GPS and camera details
//! into converted JPEGs.

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};

use chrono::Utc;

use crate::immich::{Asset, AssetType, Client, ImmichError, Rendition};
use crate::project::Item;
use crate::project::gallery::ImmichLink;
use crate::video::{self, VideoError};

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("unsupported asset type")]
    Unsupported,
    #[error(
        "Immich sent {0} instead of a full-size JPEG. An Immich admin needs to set \
         Administration → Settings → Image Settings → Full-size image → Format to JPEG."
    )]
    FullSizeNotJpeg(String),
    #[error(
        "Immich sent its smaller preview instead of the full-size image. Either full-size \
         images are turned off (Administration → Settings → Image Settings → Full-size image), \
         or they were turned on after these photos were uploaded: an admin then needs to run \
         Administration → Jobs → Generate Thumbnails → All."
    )]
    FullSizeTooSmall {
        got_w: u32,
        got_h: u32,
        exp_w: u32,
        exp_h: u32,
    },
    #[error("the downloaded image can't be read: {0}")]
    BadImage(String),
    #[error(transparent)]
    Immich(#[from] ImmichError),
    #[error(transparent)]
    Video(#[from] VideoError),
    #[error("writing into the project failed: {0}")]
    Io(#[from] std::io::Error),
}

/// A file now in the project folder, with its gallery.json entry.
#[derive(Debug, Clone)]
pub struct Imported {
    pub file_name: String,
    pub item: Item,
}

/// Downloads `asset` into `dest_dir` (an absolute folder inside the project).
pub async fn import_asset(
    client: &Client,
    asset: &Asset,
    dest_dir: &Path,
    added_by: &str,
) -> Result<Imported, ImportError> {
    let original = Path::new(&asset.original_file_name);
    let stem = original
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&asset.id)
        .to_string();
    let original_ext = original
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let wanted_name = match asset.kind {
        AssetType::Image if asset.is_jpeg() => asset.original_file_name.clone(),
        AssetType::Image => format!("{stem}.jpg"),
        AssetType::Video => format!("{stem}.mp4"),
        AssetType::Other => return Err(ImportError::Unsupported),
    };
    // Reserve the name with a hidden partial file, so concurrent imports never
    // pick the same name and a failure never leaves a half-written file where
    // reconcile would pick it up.
    let (file_name, partial) = reserve_name(dest_dir, &wanted_name)?;

    let result = match asset.kind {
        AssetType::Video => import_video(client, asset, &original_ext, &partial).await,
        _ if asset.is_jpeg() => download_checked(client, asset, Rendition::Original, &partial)
            .await
            .map(|()| "none".to_string()),
        _ => download_checked(client, asset, Rendition::FullSize, &partial)
            .await
            .map(|()| format!("{original_ext}→jpeg (Immich full-size)")),
    };
    let taken_at = crate::metadata::from_immich(asset);
    // Immich's full-size JPEG may leave out when it was taken; put it back.
    let result = match (result, taken_at) {
        (Ok(c), Some(taken)) if asset.kind == AssetType::Image && !asset.is_jpeg() => {
            let path = partial.clone();
            tokio::task::spawn_blocking(move || crate::metadata::write_jpeg_taken_at(&path, taken))
                .await
                .map_err(io::Error::other)
                .and_then(|r| r)
                .map(|()| c)
                .map_err(ImportError::from)
        }
        (r, _) => r,
    };
    let conversion = match result {
        Ok(c) => c,
        Err(e) => {
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(e);
        }
    };
    tokio::fs::rename(&partial, dest_dir.join(&file_name)).await?;
    if let Some(taken) = taken_at {
        // Only so file browsers sort it right; not worth failing over.
        let _ = crate::metadata::set_file_time(&dest_dir.join(&file_name), taken);
    }

    Ok(Imported {
        file_name,
        item: Item {
            immich: Some(ImmichLink {
                asset_id: asset.id.clone(),
                checksum: asset.checksum.clone(),
                original_file_name: asset.original_file_name.clone(),
            }),
            conversion: Some(conversion),
            added_by: Some(added_by.to_string()),
            added_at: Some(Utc::now()),
            taken_at,
            ..Default::default()
        },
    })
}

/// Downloads a video to a local temp folder, converts it there, and copies
/// the MP4 to `dest`. Returns the conversion description.
async fn import_video(
    client: &Client,
    asset: &Asset,
    original_ext: &str,
    dest: &Path,
) -> Result<String, ImportError> {
    let work = tempfile::tempdir()?;
    let original = work.path().join(format!("original.{original_ext}"));
    let converted = work.path().join("converted.mp4");

    client
        .download_to(&asset.id, Rendition::Original, &original)
        .await?;
    let how = video::convert(&original, &converted).await?;
    tokio::fs::copy(&converted, dest).await?;
    Ok(format!("{original_ext}→mp4, {how}"))
}

async fn download_checked(
    client: &Client,
    asset: &Asset,
    rendition: Rendition,
    dest: &Path,
) -> Result<(), ImportError> {
    let content_type = client.download_to(&asset.id, rendition, dest).await?;
    if rendition == Rendition::FullSize {
        let ct = content_type.unwrap_or_else(|| "an unknown format".into());
        if ct != "image/jpeg" {
            return Err(ImportError::FullSizeNotJpeg(ct));
        }
        let got = jpeg_dimensions(dest)?;
        if let Some(expected) = asset.original_dimensions() {
            check_full_size(got, expected)?;
        }
    }
    Ok(())
}

fn jpeg_dimensions(path: &Path) -> Result<(u32, u32), ImportError> {
    image::ImageReader::open(path)?
        .with_guessed_format()?
        .into_dimensions()
        .map_err(|e| ImportError::BadImage(e.to_string()))
}

/// The full-size rendition must be (about) as large as the original, in
/// either orientation. A smaller image means Immich fell back to its preview.
fn check_full_size(got: (u32, u32), expected: (u32, u32)) -> Result<(), ImportError> {
    const TOLERANCE: u32 = 2;
    let long = |(w, h): (u32, u32)| w.max(h);
    if long(got) + TOLERANCE < long(expected) {
        return Err(ImportError::FullSizeTooSmall {
            got_w: got.0,
            got_h: got.1,
            exp_w: expected.0,
            exp_h: expected.1,
        });
    }
    Ok(())
}

/// A readable summary of an import: failures grouped by reason, plus assets
/// skipped because they were already in the gallery. `None` if all went well.
pub fn summarize(
    total: usize,
    skipped: &[String],
    failures: &[(String, String)],
) -> Option<String> {
    let mut parts = Vec::new();
    if !failures.is_empty() {
        let mut by_reason: Vec<(&str, Vec<&str>)> = Vec::new();
        for (name, reason) in failures {
            match by_reason.iter_mut().find(|(r, _)| r == reason) {
                Some((_, names)) => names.push(name),
                None => by_reason.push((reason, vec![name])),
            }
        }
        parts.push(format!("{} of {total} couldn't be added.", failures.len()));
        for (reason, names) in by_reason {
            parts.push(format!("{} — {reason}", names.join(", ")));
        }
    }
    if !skipped.is_empty() {
        parts.push(format!(
            "Skipped {} already in this gallery: {}",
            skipped.len(),
            skipped.join(", ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Picks `name`, or `stem (2).ext`, `stem (3).ext`, … — the first that has
/// neither a file nor a reservation — and reserves it by creating its hidden
/// partial file. Returns the name and the partial file's path.
fn reserve_name(dir: &Path, name: &str) -> io::Result<(String, PathBuf)> {
    let p = PathBuf::from(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = p.extension().and_then(|e| e.to_str());
    let candidates = std::iter::once(name.to_string()).chain((2..).map(|i| match ext {
        Some(ext) => format!("{stem} ({i}).{ext}"),
        None => format!("{stem} ({i})"),
    }));
    for candidate in candidates {
        if dir.join(&candidate).exists() {
            continue;
        }
        let partial = dir.join(format!(".{candidate}.part"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&partial)
        {
            Ok(_) => return Ok((candidate, partial)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("the candidate names never run out")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{http_response, one_shot_server};

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut out)
            .encode(
                &vec![128u8; (w * h * 3) as usize],
                w,
                h,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        out
    }

    fn heic_asset(w: u32, h: u32) -> Asset {
        serde_json::from_value(serde_json::json!({
            "id": "asset-1", "type": "IMAGE", "originalFileName": "IMG_0412.HEIC",
            "originalMimeType": "image/heic", "checksum": "sum",
            "localDateTime": "2026-07-04T20:15:00.000Z",
            "exifInfo": {
                "exifImageWidth": w, "exifImageHeight": h,
                "dateTimeOriginal": "2026-07-05T01:15:00.000Z"
            }
        }))
        .unwrap()
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn converts_non_jpeg_via_full_size() {
        let dir = tempfile::tempdir().unwrap();
        let (url, server) =
            one_shot_server(http_response("200 OK", "image/jpeg", &jpeg(32, 24))).await;
        let client = Client::new(&url, "k").unwrap();

        let imported = import_asset(&client, &heic_asset(32, 24), dir.path(), "jo")
            .await
            .unwrap();

        assert_eq!(imported.file_name, "IMG_0412.jpg");
        assert_eq!(files_in(dir.path()), ["IMG_0412.jpg"]);
        let link = imported.item.immich.unwrap();
        assert_eq!(link.asset_id, "asset-1");
        assert_eq!(link.original_file_name, "IMG_0412.HEIC");
        assert_eq!(
            imported.item.conversion.as_deref(),
            Some("heic→jpeg (Immich full-size)")
        );
        // When it was taken: in the gallery, in the JPEG, and as the file's time.
        let taken = chrono::DateTime::parse_from_rfc3339("2026-07-04T20:15:00-05:00").unwrap();
        assert_eq!(imported.item.taken_at, Some(taken));
        let path = dir.path().join("IMG_0412.jpg");
        assert_eq!(crate::metadata::read_taken_at(&path), Some(taken));
        let modified: chrono::DateTime<Utc> = path.metadata().unwrap().modified().unwrap().into();
        assert_eq!(modified, taken.to_utc());
        let request = server.await.unwrap();
        assert!(
            request.starts_with("GET /api/assets/asset-1/thumbnail?size=fullsize "),
            "{request}"
        );
    }

    #[tokio::test]
    async fn rejects_webp_full_size_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _server) =
            one_shot_server(http_response("200 OK", "image/webp", b"RIFF....WEBP")).await;
        let client = Client::new(&url, "k").unwrap();

        let err = import_asset(&client, &heic_asset(32, 24), dir.path(), "jo")
            .await
            .unwrap_err();
        assert!(matches!(err, ImportError::FullSizeNotJpeg(ref ct) if ct == "image/webp"));
        assert!(files_in(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn rejects_preview_sized_full_size() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _server) =
            one_shot_server(http_response("200 OK", "image/jpeg", &jpeg(16, 12))).await;
        let client = Client::new(&url, "k").unwrap();

        let err = import_asset(&client, &heic_asset(4032, 3024), dir.path(), "jo")
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ImportError::FullSizeTooSmall { got_w: 16, .. }
        ));
        assert!(files_in(dir.path()).is_empty());
    }

    #[test]
    fn summary_groups_failures_by_reason() {
        let f = |n: &str, r: &str| (n.to_string(), r.to_string());
        let s = summarize(
            5,
            &["IMG_9.JPG".into()],
            &[
                f("a.HEIC", "preview"),
                f("b.MOV", "video"),
                f("c.HEIC", "preview"),
            ],
        )
        .unwrap();
        assert_eq!(
            s,
            "3 of 5 couldn't be added.\n\
             a.HEIC, c.HEIC — preview\n\
             b.MOV — video\n\
             Skipped 1 already in this gallery: IMG_9.JPG"
        );
        assert_eq!(summarize(2, &[], &[]), None);
    }

    #[test]
    fn reserve_name_skips_existing_files_and_reservations() {
        let dir = tempfile::tempdir().unwrap();
        let (a, pa) = reserve_name(dir.path(), "IMG_1.jpg").unwrap();
        assert_eq!(a, "IMG_1.jpg");
        assert!(pa.ends_with(".IMG_1.jpg.part") && pa.exists());

        // Same name again while the first is still downloading.
        let (b, _) = reserve_name(dir.path(), "IMG_1.jpg").unwrap();
        assert_eq!(b, "IMG_1 (2).jpg");

        // A finished file also blocks its name.
        std::fs::rename(&pa, dir.path().join("IMG_1.jpg")).unwrap();
        let (c, _) = reserve_name(dir.path(), "IMG_1.jpg").unwrap();
        assert_eq!(c, "IMG_1 (3).jpg");
    }

    #[tokio::test]
    async fn imports_video_as_mp4() {
        let Some(tools) = crate::video::ffmpeg::tests::tools_or_skip() else {
            return;
        };
        let src = tempfile::tempdir().unwrap();
        let clip = src.path().join("clip.mov");
        crate::video::ffmpeg::tests::make_clip(
            &tools,
            &clip,
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error",
                "-tag:v",
                "hvc1",
                "-c:a",
                "aac",
            ],
        )
        .await;
        let (url, server) = one_shot_server(http_response(
            "200 OK",
            "video/quicktime",
            &std::fs::read(&clip).unwrap(),
        ))
        .await;
        let client = Client::new(&url, "k").unwrap();
        let asset: Asset = serde_json::from_value(serde_json::json!({
            "id": "vid-1", "type": "VIDEO", "originalFileName": "IMG_0415.MOV", "checksum": "sum"
        }))
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let imported = import_asset(&client, &asset, dir.path(), "jo")
            .await
            .unwrap();

        assert_eq!(imported.file_name, "IMG_0415.mp4");
        assert_eq!(files_in(dir.path()), ["IMG_0415.mp4"]);
        assert_eq!(
            imported.item.conversion.as_deref(),
            Some("mov→mp4, hevc→h264")
        );
        let p = crate::video::ffmpeg::probe(&tools, &dir.path().join("IMG_0415.mp4"))
            .await
            .unwrap();
        assert_eq!(p.video_codec, "h264");
        assert!(
            server
                .await
                .unwrap()
                .starts_with("GET /api/assets/vid-1/original ")
        );
    }

    #[test]
    fn full_size_check_accepts_rotation_and_rejects_previews() {
        assert!(check_full_size((4032, 3024), (4032, 3024)).is_ok());
        assert!(check_full_size((3024, 4032), (4032, 3024)).is_ok());
        assert!(check_full_size((4031, 3023), (4032, 3024)).is_ok());
        assert!(matches!(
            check_full_size((1440, 1080), (4032, 3024)),
            Err(ImportError::FullSizeTooSmall { .. })
        ));
    }
}
