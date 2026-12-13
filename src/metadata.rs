//! When a photo or video was taken: read from Immich, read from the file
//! itself (Exif in a JPEG, the recording date in an MP4), and written into a
//! converted JPEG that lacks it.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};

use crate::immich::Asset;

/// When Immich says `asset` was taken, in the time zone it was taken in.
///
/// Immich gives the moment (Exif's original date, else the file's creation
/// time) in UTC, and the same moment as the local clock read it
/// (`localDateTime`, written as if it were UTC). Their difference is the
/// offset.
pub fn from_immich(asset: &Asset) -> Option<DateTime<FixedOffset>> {
    let parse = |s: &str| DateTime::parse_from_rfc3339(s).ok().map(|d| d.to_utc());
    let moment = asset
        .exif_info
        .as_ref()
        .and_then(|e| e.date_time_original.as_deref())
        .and_then(parse)
        .or_else(|| asset.file_created_at.as_deref().and_then(parse))?;
    let offset = asset
        .local_date_time
        .as_deref()
        .and_then(parse)
        .map(|local| (local - moment).num_seconds())
        // Whole minutes, and only a real time-zone offset.
        .filter(|s| s % 60 == 0 && s.abs() <= 14 * 3600)
        .and_then(|s| FixedOffset::east_opt(s as i32))
        .unwrap_or(FixedOffset::east_opt(0).expect("zero is valid"));
    Some(moment.with_timezone(&offset))
}

/// When the photo or video at `path` was taken, from the file. Reads only
/// the parts that hold it, so it's quick on large files.
pub fn read_taken_at(path: &Path) -> Option<DateTime<FixedOffset>> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => jpeg_taken_at(path),
        "mp4" | "mov" | "m4v" => mp4_taken_at(path).ok().flatten(),
        _ => None,
    }
}

fn jpeg_taken_at(path: &Path) -> Option<DateTime<FixedOffset>> {
    use exif::{In, Tag, Value};
    let mut reader = BufReader::new(File::open(path).ok()?);
    let exif = exif::Reader::new().read_from_container(&mut reader).ok()?;
    let ascii = |tag| match &exif.get_field(tag, In::PRIMARY)?.value {
        Value::Ascii(v) => v.first().cloned(),
        _ => None,
    };
    let (date, offset) = [
        (Tag::DateTimeOriginal, Tag::OffsetTimeOriginal),
        (Tag::DateTimeDigitized, Tag::OffsetTimeDigitized),
        (Tag::DateTime, Tag::OffsetTime),
    ]
    .into_iter()
    .find_map(|(d, o)| Some((ascii(d)?, ascii(o))))?;
    let mut dt = exif::DateTime::from_ascii(&date).ok()?;
    if let Some(o) = offset {
        let _ = dt.parse_offset(&o);
    }
    let naive = NaiveDate::from_ymd_opt(dt.year.into(), dt.month.into(), dt.day.into())?
        .and_hms_opt(dt.hour.into(), dt.minute.into(), dt.second.into())?;
    match dt
        .offset
        .and_then(|m| FixedOffset::east_opt(i32::from(m) * 60))
    {
        Some(offset) => offset.from_local_datetime(&naive).single(),
        // No offset recorded: the camera's clock was presumably local time.
        None => in_local_time(naive),
    }
}

fn in_local_time(naive: NaiveDateTime) -> Option<DateTime<FixedOffset>> {
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|d| d.fixed_offset())
}

/// An MP4's recording date: the `©day` tag (which our conversions write and
/// cameras use), else the movie header's creation time.
fn mp4_taken_at(path: &Path) -> io::Result<Option<DateTime<FixedOffset>>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    // Walk the top-level boxes to `moov`; media data is skipped, not read.
    let mut pos = 0;
    let moov = loop {
        if pos + 8 > len {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(pos))?;
        let mut head = [0; 16];
        file.read_exact(&mut head[..8])?;
        let mut size = u64::from(u32::from_be_bytes(head[..4].try_into().unwrap()));
        let mut header = 8;
        if size == 1 {
            file.read_exact(&mut head[8..])?;
            size = u64::from_be_bytes(head[8..].try_into().unwrap());
            header = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < header {
            return Ok(None);
        }
        if &head[4..8] == b"moov" {
            // The header of a long film is a few MB at most.
            let body = (size - header).min(64 << 20);
            let mut moov = vec![0; body as usize];
            file.read_exact(&mut moov)?;
            break moov;
        }
        pos += size;
    };
    Ok(find_day(&moov).or_else(|| mvhd_time(&moov)))
}

/// The child boxes of `data` as (type, body).
pub(crate) fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        if data.len() < 8 {
            return None;
        }
        let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        let size = if size == 0 { data.len() } else { size };
        if size < 8 || size > data.len() {
            return None;
        }
        let (this, rest) = data.split_at(size);
        data = rest;
        Some((&this[4..8], &this[8..]))
    })
}

/// `©day` in `moov/udta`, as QuickTime text or in an iTunes-style item list
/// (`udta/meta/ilst`).
pub(crate) fn find_day(moov: &[u8]) -> Option<DateTime<FixedOffset>> {
    const DAY: &[u8] = b"\xa9day";
    let udta = boxes(moov).find(|(t, _)| *t == b"udta")?.1;
    for (kind, body) in boxes(udta) {
        if kind == DAY && body.len() > 4 {
            // 16-bit length, 16-bit language, then the text.
            let n = u16::from_be_bytes([body[0], body[1]]) as usize;
            let text = body.get(4..4 + n)?;
            if let Some(d) = parse_date(text) {
                return Some(d);
            }
        }
        if kind == b"meta" {
            // A full box (version and flags first), except in some QuickTime files.
            let inner = if body.get(4..8) == Some(b"hdlr") {
                body
            } else {
                body.get(4..)?
            };
            let ilst = boxes(inner).find(|(t, _)| *t == b"ilst")?.1;
            let day = boxes(ilst).find(|(t, _)| *t == DAY)?.1;
            let data = boxes(day).find(|(t, _)| *t == b"data")?.1;
            // Type and locale, then the text.
            if let Some(d) = parse_date(data.get(8..)?) {
                return Some(d);
            }
        }
    }
    None
}

pub(crate) fn parse_date(text: &[u8]) -> Option<DateTime<FixedOffset>> {
    let text = std::str::from_utf8(text)
        .ok()?
        .trim_end_matches('\0')
        .trim();
    DateTime::parse_from_rfc3339(text)
        .or_else(|_| DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%z"))
        .or_else(|_| DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .ok()
        .or_else(|| {
            let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").ok()?;
            in_local_time(naive)
        })
}

/// The movie header's creation time (seconds since 1904, UTC). Zero means unset.
pub(crate) fn mvhd_time(moov: &[u8]) -> Option<DateTime<FixedOffset>> {
    let mvhd = boxes(moov).find(|(t, _)| *t == b"mvhd")?.1;
    let secs = match mvhd.first()? {
        1 => u64::from_be_bytes(mvhd.get(4..12)?.try_into().ok()?),
        _ => u64::from(u32::from_be_bytes(mvhd.get(4..8)?.try_into().ok()?)),
    };
    const MAC_TO_UNIX: i64 = 2_082_844_800;
    let unix = i64::try_from(secs).ok()?.checked_sub(MAC_TO_UNIX)?;
    (secs != 0)
        .then(|| DateTime::<Utc>::from_timestamp(unix, 0))
        .flatten()
        .map(|d| d.fixed_offset())
}

/// Writes when the picture was taken into a JPEG that doesn't say: the Exif
/// original and digitized dates, with their time-zone offset. Everything
/// else in the file is left as it is.
pub fn write_jpeg_taken_at(path: &Path, taken: DateTime<FixedOffset>) -> io::Result<()> {
    use little_exif::exif_tag::ExifTag;
    use little_exif::metadata::Metadata;
    if jpeg_taken_at(path).is_some() {
        return Ok(());
    }
    // little_exif goes by the extension, and imports write to a partial file.
    let mut bytes = std::fs::read(path)?;
    let mut metadata = Metadata::new_from_vec(&bytes, little_exif::filetype::FileExtension::JPEG)
        .unwrap_or_else(|_| Metadata::new());
    let date = taken.format("%Y:%m:%d %H:%M:%S").to_string();
    let offset = taken.format("%:z").to_string();
    metadata.set_tag(ExifTag::DateTimeOriginal(date.clone()));
    metadata.set_tag(ExifTag::CreateDate(date));
    metadata.set_tag(ExifTag::OffsetTimeOriginal(offset.clone()));
    metadata.set_tag(ExifTag::OffsetTimeDigitized(offset));
    metadata.write_to_vec(&mut bytes, little_exif::filetype::FileExtension::JPEG)?;
    crate::project::write_atomic(path, &bytes)
}

/// Sets the file's modification time to when it was taken, so file browsers
/// sort it there too.
pub fn set_file_time(path: &Path, taken: DateTime<FixedOffset>) -> io::Result<()> {
    File::options()
        .write(true)
        .open(path)?
        .set_modified(taken.to_utc().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    #[test]
    fn immich_dates_keep_their_time_zone() {
        let asset: Asset = serde_json::from_value(serde_json::json!({
            "id": "a", "type": "IMAGE", "originalFileName": "IMG_1.HEIC", "checksum": "x",
            "localDateTime": "2026-07-04T13:30:00.000Z",
            "fileCreatedAt": "2026-07-05T00:00:00.000Z",
            "exifInfo": { "dateTimeOriginal": "2026-07-04T18:30:00.000Z" }
        }))
        .unwrap();
        let taken = from_immich(&asset).unwrap();
        assert_eq!(taken, at("2026-07-04T13:30:00-05:00"));
        assert_eq!(taken.to_rfc3339(), "2026-07-04T13:30:00-05:00");

        // No Exif date: the file's creation time, still in local time.
        let asset: Asset = serde_json::from_value(serde_json::json!({
            "id": "a", "type": "IMAGE", "originalFileName": "a.jpg", "checksum": "x",
            "localDateTime": "2026-01-02T05:00:00.000Z",
            "fileCreatedAt": "2026-01-02T04:00:00.000Z"
        }))
        .unwrap();
        assert_eq!(
            from_immich(&asset).unwrap(),
            at("2026-01-02T05:00:00+01:00")
        );
    }

    #[test]
    fn writes_and_reads_a_jpeg_date() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        image::RgbImage::new(8, 8).save(&path).unwrap();
        assert_eq!(read_taken_at(&path), None);

        let taken = at("2026-07-04T13:30:05-05:00");
        write_jpeg_taken_at(&path, taken).unwrap();
        assert_eq!(read_taken_at(&path), Some(taken));
        // Still a picture.
        assert_eq!(image::open(&path).unwrap().width(), 8);

        // A date that's there is kept.
        write_jpeg_taken_at(&path, at("2020-01-01T00:00:00Z")).unwrap();
        assert_eq!(read_taken_at(&path), Some(taken));

        set_file_time(&path, taken).unwrap();
        let modified: DateTime<Utc> = path.metadata().unwrap().modified().unwrap().into();
        assert_eq!(modified, taken.to_utc());
    }

    #[test]
    fn reads_an_mp4_date() {
        // ftyp, then moov with mvhd and udta/meta/ilst/©day, then mdat.
        fn bx(kind: &[u8], body: &[u8]) -> Vec<u8> {
            let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            b.extend_from_slice(kind);
            b.extend_from_slice(body);
            b
        }
        let mut mvhd = vec![0; 4];
        // 2026-07-04T18:30:00Z in seconds since 1904.
        mvhd.extend_from_slice(&((1_783_189_800i64 + 2_082_844_800) as u32).to_be_bytes());
        mvhd.extend_from_slice(&[0; 92]);
        let text = b"2026-07-04T13:30:00-0500";
        let data = bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], text].concat());
        let ilst = bx(b"ilst", &bx(b"\xa9day", &data));
        let meta = bx(b"meta", &[&[0, 0, 0, 0][..], &ilst].concat());
        let moov = bx(b"moov", &[bx(b"mvhd", &mvhd), bx(b"udta", &meta)].concat());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        let file = [bx(b"ftyp", b"isom"), bx(b"mdat", &[0; 100]), moov.clone()].concat();
        std::fs::write(&path, file).unwrap();
        assert_eq!(read_taken_at(&path), Some(at("2026-07-04T13:30:00-05:00")));

        // Without ©day, the header's time.
        let moov = bx(b"moov", &bx(b"mvhd", &mvhd));
        std::fs::write(&path, [bx(b"ftyp", b"isom"), moov].concat()).unwrap();
        assert_eq!(read_taken_at(&path), Some(at("2026-07-04T18:30:00Z")));
    }
}
