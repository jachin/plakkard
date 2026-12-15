//! Finishing an MP4 written by a system encoder that doesn't carry over
//! what the original said (Windows' Media Foundation): the recording date
//! and place, and which way up the video is. Also puts the index (`moov`)
//! before the media data ("faststart"), as the other conversions do, so it
//! plays while downloading, and starts the video with the sound: Media
//! Foundation leaves the decoding delay of H.264's reordered frames (two
//! frames, typically) at the start of the video, without the edit list
//! that would skip it.
//!
//! Works on the file's boxes directly; the media data is copied, never read
//! into memory.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use chrono::{DateTime, FixedOffset};

use crate::metadata::{boxes, find_day, mvhd_time, parse_date};

/// What to carry over from the original into the converted file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Carry {
    /// When it was recorded.
    pub date: Option<DateTime<FixedOffset>>,
    /// Where, in ISO 6709 (`+37.7749-122.4194+010.000/`).
    pub location: Option<String>,
    /// The video track's display matrix (which way up), if it isn't the
    /// identity: nine 32-bit fixed-point numbers, as in the file.
    pub matrix: Option<[u8; 36]>,
}

/// The identity display matrix: shown as stored.
const IDENTITY: [u8; 36] = {
    let mut m = [0; 36];
    // a = 1.0, d = 1.0 (16.16), w = 1.0 (2.30).
    m[2] = 1;
    m[18] = 1;
    m[32] = 0x40;
    m
};

/// iPhones write the date and place as QuickTime metadata (`moov/meta`,
/// keys and an item list) under these names.
const APPLE_DATE: &[u8] = b"com.apple.quicktime.creationdate";
const APPLE_PLACE: &[u8] = b"com.apple.quicktime.location.ISO6709";
const DAY: [u8; 4] = *b"\xa9day";
const XYZ: [u8; 4] = *b"\xa9xyz";
const UDTA: [u8; 4] = *b"udta";
const TKHD: [u8; 4] = *b"tkhd";
const MDIA: [u8; 4] = *b"mdia";
/// "und" (undetermined) as a packed ISO 639-2 language code.
const UND: u16 = 0x55c4;

/// Reads what [`finish`] should carry over from the original at `path`.
pub fn read_carry(path: &Path) -> io::Result<Carry> {
    let mut file = File::open(path)?;
    let Some(moov) = top_boxes(&mut file)?
        .into_iter()
        .find(|b| &b.kind == b"moov")
    else {
        return Ok(Carry::default());
    };
    let moov = moov.read_body(&mut file)?;
    let date = apple_meta(&moov, APPLE_DATE)
        .and_then(parse_date)
        .or_else(|| find_day(&moov))
        .or_else(|| mvhd_time(&moov));
    let location = apple_meta(&moov, APPLE_PLACE)
        .or_else(|| udta_text(&moov, XYZ))
        .and_then(|v| String::from_utf8(v.to_vec()).ok())
        .map(|s| s.trim_end_matches('\0').trim().to_string())
        .filter(|s| !s.is_empty());
    let matrix = video_tkhd(&moov)
        .and_then(tkhd_matrix)
        .filter(|m| *m != IDENTITY);
    Ok(Carry {
        date,
        location,
        matrix,
    })
}

/// Writes `carry` into the MP4 at `path` (what it doesn't already say) and
/// moves its index to the front. The file is replaced only once the new one
/// is complete.
pub fn finish(path: &Path, carry: &Carry) -> io::Result<()> {
    let mut file = File::open(path)?;
    let top = top_boxes(&mut file)?;
    let moov_at = top
        .iter()
        .position(|b| &b.kind == b"moov")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the MP4 has no index"))?;
    let mut moov = parse(&top[moov_at].read_body(&mut file)?);
    add_udta(&mut moov, carry);
    if let Some(matrix) = carry.matrix {
        set_video_matrix(&mut moov, matrix);
    }
    skip_decoding_delay(&mut moov);

    // The new order: the other boxes as they were, with the index just
    // before the first media data.
    let others: Vec<&TopBox> = top.iter().filter(|b| &b.kind != b"moov").collect();
    let insert_at = others
        .iter()
        .position(|b| &b.kind == b"mdat")
        .unwrap_or(others.len());
    let others_len: u64 = others.iter().map(|b| b.size).sum();
    // Offsets need 64 bits once the file is past 4 GB.
    let co64 = others_len + body_len(&moov, false) + 8 > u64::from(u32::MAX);
    let moov_len = 8 + body_len(&moov, co64);
    let mut new_start = Vec::with_capacity(others.len());
    let mut at = 0;
    for (i, b) in others.iter().enumerate() {
        if i == insert_at {
            at += moov_len;
        }
        new_start.push(at);
        at += b.size;
    }
    // Media offsets point into the other boxes, which only moved.
    let moved = |old: u64| -> u64 {
        others
            .iter()
            .zip(&new_start)
            .find(|(b, _)| old >= b.start && old < b.start + b.size)
            .map_or(old, |(b, &new)| old - b.start + new)
    };
    let mut moov_bytes = Vec::with_capacity(moov_len as usize);
    write_node(
        &Node::Container {
            kind: *b"moov",
            children: moov,
        },
        &mut moov_bytes,
        &moved,
        co64,
    )?;
    debug_assert_eq!(moov_bytes.len() as u64, moov_len);

    let tmp = path.with_extension("mp4.finishing");
    let result = (|| {
        let mut out = BufWriter::new(File::create(&tmp)?);
        for (i, b) in others.iter().enumerate() {
            if i == insert_at {
                out.write_all(&moov_bytes)?;
            }
            file.seek(SeekFrom::Start(b.start))?;
            let copied = io::copy(&mut (&mut file).take(b.size), &mut out)?;
            if copied != b.size {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the MP4 ended early",
                ));
            }
        }
        if insert_at == others.len() {
            out.write_all(&moov_bytes)?;
        }
        let out = out.into_inner().map_err(|e| e.into_error())?;
        crate::project::sync(&out)
    })();
    drop(file);
    match result {
        Ok(()) => std::fs::rename(&tmp, path),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// A box at the top level of the file.
struct TopBox {
    kind: [u8; 4],
    start: u64,
    header: u64,
    /// The whole box, header included.
    size: u64,
}

impl TopBox {
    fn read_body(&self, file: &mut File) -> io::Result<Vec<u8>> {
        let len = self.size - self.header;
        // An index is a few MB even for a long film.
        if len > 256 << 20 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the MP4's index is implausibly large",
            ));
        }
        file.seek(SeekFrom::Start(self.start + self.header))?;
        let mut body = vec![0; len as usize];
        file.read_exact(&mut body)?;
        Ok(body)
    }
}

fn top_boxes(file: &mut File) -> io::Result<Vec<TopBox>> {
    let len = file.metadata()?.len();
    let mut found = Vec::new();
    let mut pos = 0;
    while pos + 8 <= len {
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
        if size < header || pos + size > len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the MP4's boxes don't add up",
            ));
        }
        found.push(TopBox {
            kind: head[4..8].try_into().unwrap(),
            start: pos,
            header,
            size,
        });
        pos += size;
    }
    Ok(found)
}

/// A box inside the index: either one we look into, or bytes we keep.
#[derive(Debug, Clone)]
enum Node {
    Container { kind: [u8; 4], children: Vec<Node> },
    Leaf { kind: [u8; 4], body: Vec<u8> },
}

/// Boxes on the way to the chunk offsets (`stco`/`co64`) and the track
/// header, and the user data we add to.
const CONTAINERS: [&[u8; 4]; 6] = [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"udta"];

fn parse(data: &[u8]) -> Vec<Node> {
    boxes(data)
        .map(|(kind, body)| {
            let kind: [u8; 4] = kind.try_into().unwrap();
            if CONTAINERS.contains(&&kind) {
                Node::Container {
                    kind,
                    children: parse(body),
                }
            } else {
                Node::Leaf {
                    kind,
                    body: body.to_vec(),
                }
            }
        })
        .collect()
}

/// The length of a box's body once written (offsets in 64 bits if `co64`).
fn body_len(nodes: &[Node], co64: bool) -> u64 {
    nodes.iter().map(|n| node_len(n, co64)).sum()
}

fn node_len(node: &Node, co64: bool) -> u64 {
    8 + match node {
        Node::Container { children, .. } => body_len(children, co64),
        Node::Leaf { kind, body } if kind == b"stco" && co64 => {
            // 32-bit offsets become 64-bit ones.
            let count = entry_count(body);
            8 + count * 8
        }
        Node::Leaf { body, .. } => body.len() as u64,
    }
}

fn entry_count(body: &[u8]) -> u64 {
    body.get(4..8)
        .map_or(0, |c| u64::from(u32::from_be_bytes(c.try_into().unwrap())))
}

fn write_node(
    node: &Node,
    out: &mut Vec<u8>,
    moved: &dyn Fn(u64) -> u64,
    co64: bool,
) -> io::Result<()> {
    let size = u32::try_from(node_len(node, co64))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a box is too large"))?;
    match node {
        Node::Container { kind, children } => {
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(kind);
            for child in children {
                write_node(child, out, moved, co64)?;
            }
        }
        Node::Leaf { kind, body } if kind == b"stco" || kind == b"co64" => {
            let wide = kind == b"co64";
            let count = entry_count(body) as usize;
            let width = if wide { 8 } else { 4 };
            let entries = body
                .get(8..8 + count * width)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a short chunk table"))?;
            let write_wide = wide || co64;
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(if write_wide { b"co64" } else { b"stco" });
            out.extend_from_slice(&body[..8]);
            for entry in entries.chunks_exact(width) {
                let old = if wide {
                    u64::from_be_bytes(entry.try_into().unwrap())
                } else {
                    u64::from(u32::from_be_bytes(entry.try_into().unwrap()))
                };
                let new = moved(old);
                if write_wide {
                    out.extend_from_slice(&new.to_be_bytes());
                } else {
                    let new = u32::try_from(new).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "a chunk offset overflowed")
                    })?;
                    out.extend_from_slice(&new.to_be_bytes());
                }
            }
        }
        Node::Leaf { kind, body } => {
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
        }
    }
    Ok(())
}

/// Adds the date (`©day`) and place (`©xyz`) as QuickTime text in
/// `moov/udta`, where the file doesn't already say.
fn add_udta(moov: &mut Vec<Node>, carry: &Carry) {
    let mut items = Vec::new();
    let has = |moov: &[Node], kind: [u8; 4]| {
        moov.iter().any(|n| match n {
            Node::Container {
                kind: UDTA,
                children,
            } => children
                .iter()
                .any(|c| matches!(c, Node::Leaf { kind: ck, .. } if *ck == kind)),
            _ => false,
        })
    };
    if let Some(date) = carry.date
        && !has(moov, DAY)
    {
        let utc = date.to_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        items.push(text_atom(DAY, &utc));
    }
    if let Some(place) = &carry.location
        && !has(moov, XYZ)
    {
        items.push(text_atom(XYZ, place));
    }
    if items.is_empty() {
        return;
    }
    let udta = moov.iter_mut().find_map(|n| match n {
        Node::Container { kind, children } if kind == b"udta" => Some(children),
        _ => None,
    });
    match udta {
        Some(children) => children.extend(items),
        None => moov.push(Node::Container {
            kind: *b"udta",
            children: items,
        }),
    }
}

/// A QuickTime user-data text item: length, language, text.
fn text_atom(kind: [u8; 4], text: &str) -> Node {
    let mut body = Vec::with_capacity(4 + text.len());
    body.extend_from_slice(&(text.len() as u16).to_be_bytes());
    body.extend_from_slice(&UND.to_be_bytes());
    body.extend_from_slice(text.as_bytes());
    Node::Leaf { kind, body }
}

/// Sets the video track's display matrix, if it still shows as stored.
fn set_video_matrix(moov: &mut [Node], matrix: [u8; 36]) {
    for trak in moov.iter_mut() {
        let Node::Container { kind, children } = trak else {
            continue;
        };
        if kind != b"trak" || !is_video(children) {
            continue;
        }
        for child in children.iter_mut() {
            if let Node::Leaf { kind, body } = child
                && kind == b"tkhd"
                && let Some(at) = matrix_offset(body)
                && body[at..at + 36] == IDENTITY
            {
                body[at..at + 36].copy_from_slice(&matrix);
            }
        }
        return;
    }
}

/// Gives the video track an edit list that starts it at its first frame
/// shown, if it has none and starts later than its sound.
fn skip_decoding_delay(moov: &mut [Node]) {
    for trak in moov.iter_mut() {
        let Node::Container { kind, children } = trak else {
            continue;
        };
        if kind != b"trak" || !is_video(children) {
            continue;
        }
        if child(children, b"edts").is_some() {
            return;
        }
        let Some(delay) = first_composition_offset(children).filter(|d| *d > 0) else {
            return;
        };
        let Some((at, duration)) = children.iter().enumerate().find_map(|(i, n)| match n {
            Node::Leaf { kind: TKHD, body } => Some((i, tkhd_duration(body)?)),
            _ => None,
        }) else {
            return;
        };
        let mut elst = vec![1, 0, 0, 0];
        elst.extend_from_slice(&1u32.to_be_bytes());
        elst.extend_from_slice(&duration.to_be_bytes());
        elst.extend_from_slice(&i64::from(delay).to_be_bytes());
        // Played at normal speed.
        elst.extend_from_slice(&[0, 1, 0, 0]);
        children.insert(
            at + 1,
            Node::Container {
                kind: *b"edts",
                children: vec![Node::Leaf {
                    kind: *b"elst",
                    body: elst,
                }],
            },
        );
        return;
    }
}

/// How much later than it's decoded the first frame is shown
/// (`mdia/minf/stbl/ctts`), in the track's time units.
fn first_composition_offset(trak: &[Node]) -> Option<u32> {
    let mdia = child(trak, b"mdia")?;
    let minf = child(children(mdia), b"minf")?;
    let stbl = child(children(minf), b"stbl")?;
    let Node::Leaf { body, .. } = child(children(stbl), b"ctts")? else {
        return None;
    };
    // Version and flags, count, then (samples, offset) pairs.
    (entry_count(body) > 0).then_some(())?;
    let offset = i32::from_be_bytes(body.get(12..16)?.try_into().ok()?);
    u32::try_from(offset).ok()
}

/// The first box of a kind among `nodes`.
fn child<'a>(nodes: &'a [Node], want: &[u8; 4]) -> Option<&'a Node> {
    nodes.iter().find(
        |n| matches!(n, Node::Container { kind, .. } | Node::Leaf { kind, .. } if kind == want),
    )
}

fn children(node: &Node) -> &[Node] {
    match node {
        Node::Container { children, .. } => children,
        Node::Leaf { .. } => &[],
    }
}

/// A track's length, in the movie's time units.
fn tkhd_duration(tkhd: &[u8]) -> Option<u64> {
    match tkhd.first()? {
        1 => Some(u64::from_be_bytes(tkhd.get(28..36)?.try_into().ok()?)),
        _ => Some(u64::from(u32::from_be_bytes(
            tkhd.get(20..24)?.try_into().ok()?,
        ))),
    }
}

/// Whether a track's handler is video (`mdia/hdlr` says `vide`).
fn is_video(trak: &[Node]) -> bool {
    trak.iter().any(|n| match n {
        Node::Container {
            kind: MDIA,
            children,
        } => children.iter().any(|c| {
            matches!(c, Node::Leaf { kind, body } if kind == b"hdlr" && body.get(8..12) == Some(b"vide"))
        }),
        _ => false,
    })
}

/// Where the matrix is in a `tkhd` body: after the times and ids, which
/// are 64-bit in version 1.
fn matrix_offset(tkhd: &[u8]) -> Option<usize> {
    let at = match tkhd.first()? {
        1 => 52,
        _ => 40,
    };
    (tkhd.len() >= at + 36).then_some(at)
}

fn tkhd_matrix(tkhd: &[u8]) -> Option<[u8; 36]> {
    let at = matrix_offset(tkhd)?;
    tkhd[at..at + 36].try_into().ok()
}

/// The first video track's header (`tkhd`) in a raw `moov` body.
fn video_tkhd(moov: &[u8]) -> Option<&[u8]> {
    boxes(moov)
        .filter(|(kind, _)| *kind == b"trak")
        .find(|(_, trak)| {
            boxes(trak)
                .filter(|(k, _)| *k == b"mdia")
                .flat_map(|(_, mdia)| boxes(mdia))
                .any(|(k, hdlr)| k == b"hdlr" && hdlr.get(8..12) == Some(b"vide"))
        })
        .and_then(|(_, trak)| boxes(trak).find(|(k, _)| *k == b"tkhd"))
        .map(|(_, tkhd)| tkhd)
}

/// QuickTime user-data text (`moov/udta/<kind>`): its text.
fn udta_text(moov: &[u8], kind: [u8; 4]) -> Option<&[u8]> {
    let udta = boxes(moov).find(|(t, _)| *t == b"udta")?.1;
    let body = boxes(udta).find(|(t, _)| *t == kind)?.1;
    let n = u16::from_be_bytes([*body.first()?, *body.get(1)?]) as usize;
    body.get(4..4 + n)
}

/// A value from QuickTime metadata (`moov/meta`: a list of key names, and
/// items numbered after them), by key name.
fn apple_meta<'a>(moov: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let meta = boxes(moov).find(|(t, _)| *t == b"meta")?.1;
    // QuickTime's `meta` has no version and flags; ISO's has.
    let inner = if meta.get(4..8) == Some(b"hdlr") {
        meta
    } else {
        meta.get(4..)?
    };
    let keys = boxes(inner).find(|(t, _)| *t == b"keys")?.1;
    let count = u32::from_be_bytes(keys.get(4..8)?.try_into().ok()?);
    let mut rest = keys.get(8..)?;
    let mut index = None;
    for i in 1..=count {
        let size = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        if size < 8 || size > rest.len() {
            return None;
        }
        if &rest[8..size] == key {
            index = Some(i);
            break;
        }
        rest = &rest[size..];
    }
    let index = index?.to_be_bytes();
    let ilst = boxes(inner).find(|(t, _)| *t == b"ilst")?.1;
    let item = boxes(ilst).find(|(t, _)| *t == index)?.1;
    let data = boxes(item).find(|(t, _)| *t == b"data")?.1;
    // Type and locale, then the value.
    data.get(8..)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(body);
        b
    }

    fn full(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        bx(kind, &[&[0, 0, 0, 0], body].concat())
    }

    fn tkhd(matrix: [u8; 36]) -> Vec<u8> {
        let mut body = vec![0; 80];
        // 4 seconds at 1000 a second.
        body[20..24].copy_from_slice(&4000u32.to_be_bytes());
        body[40..76].copy_from_slice(&matrix);
        bx(b"tkhd", &body)
    }

    fn hdlr(handler: &[u8; 4]) -> Vec<u8> {
        bx(b"hdlr", &[&[0; 8][..], handler, &[0; 12], b"\0"].concat())
    }

    /// A file with one video track whose two chunks sit in `mdat`, and
    /// the index after the media data (as Media Foundation writes it).
    fn mp4_with_index_last(extra_moov: &[u8]) -> (Vec<u8>, [u8; 8]) {
        let ftyp = bx(b"ftyp", b"isom\0\0\0\0isomiso2");
        let media = *b"ABCDEFGH";
        let mdat = bx(b"mdat", &media);
        let chunk0 = (ftyp.len() + 8) as u32;
        let chunk1 = chunk0 + 4;
        let stco = full(
            b"stco",
            &[
                &2u32.to_be_bytes()[..],
                &chunk0.to_be_bytes(),
                &chunk1.to_be_bytes(),
            ]
            .concat(),
        );
        // Shown two frames (of 512 units) after decoding.
        let ctts = full(
            b"ctts",
            &[
                &1u32.to_be_bytes()[..],
                &2u32.to_be_bytes(),
                &1024u32.to_be_bytes(),
            ]
            .concat(),
        );
        let stbl = bx(b"stbl", &[stco, ctts].concat());
        let minf = bx(b"minf", &stbl);
        let mdia = bx(b"mdia", &[hdlr(b"vide"), minf].concat());
        let trak = bx(b"trak", &[tkhd(IDENTITY), mdia].concat());
        let moov = bx(b"moov", &[&trak[..], extra_moov].concat());
        ([ftyp, mdat, moov].concat(), media)
    }

    /// The bytes each chunk offset points at, after the file is rewritten.
    fn chunks(file: &[u8]) -> Vec<Vec<u8>> {
        let moov = boxes(file).find(|(k, _)| *k == b"moov").unwrap().1;
        let trak = boxes(moov).find(|(k, _)| *k == b"trak").unwrap().1;
        let mdia = boxes(trak).find(|(k, _)| *k == b"mdia").unwrap().1;
        let minf = boxes(mdia).find(|(k, _)| *k == b"minf").unwrap().1;
        let stbl = boxes(minf).find(|(k, _)| *k == b"stbl").unwrap().1;
        let stco = boxes(stbl).find(|(k, _)| *k == b"stco").unwrap().1;
        stco[8..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|o| {
                let at = u32::from_be_bytes(*o) as usize;
                file[at..at + 4].to_vec()
            })
            .collect()
    }

    #[test]
    fn moves_the_index_first_and_adds_date_place_and_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.mp4");
        let (file, _) = mp4_with_index_last(&[]);
        std::fs::write(&path, &file).unwrap();
        let quarter: [u8; 36] = {
            let mut m = [0; 36];
            m[4..8].copy_from_slice(&0x10000u32.to_be_bytes());
            m[12..16].copy_from_slice(&(-0x10000i32).to_be_bytes());
            m[32] = 0x40;
            m
        };
        let carry = Carry {
            date: DateTime::parse_from_rfc3339("2026-07-04T11:30:00-07:00").ok(),
            location: Some("+52.3676+004.9041+001.000/".into()),
            matrix: Some(quarter),
        };
        finish(&path, &carry).unwrap();

        let out = std::fs::read(&path).unwrap();
        let order: Vec<&[u8]> = boxes(&out).map(|(k, _)| k).collect();
        assert_eq!(order, [b"ftyp", b"moov", b"mdat"]);
        // The chunks still point at the same media.
        assert_eq!(chunks(&out), [b"ABCD".to_vec(), b"EFGH".to_vec()]);
        // And it reads back.
        let read = read_carry(&path).unwrap();
        assert_eq!(
            read.date.map(|d| d.to_utc().to_rfc3339()),
            Some("2026-07-04T18:30:00+00:00".into())
        );
        assert_eq!(read.location.as_deref(), Some("+52.3676+004.9041+001.000/"));
        assert_eq!(read.matrix, Some(quarter));
        // The video starts at its first frame shown.
        let moov = boxes(&out).find(|(k, _)| *k == b"moov").unwrap().1;
        let trak = boxes(moov).find(|(k, _)| *k == b"trak").unwrap().1;
        let kinds: Vec<&[u8]> = boxes(trak).map(|(k, _)| k).collect();
        assert_eq!(kinds, [b"tkhd", b"edts", b"mdia"]);
        let edts = boxes(trak).find(|(k, _)| *k == b"edts").unwrap().1;
        let elst = boxes(edts).find(|(k, _)| *k == b"elst").unwrap().1;
        assert_eq!(
            elst,
            [
                &[1, 0, 0, 0, 0, 0, 0, 1][..],
                &4000u64.to_be_bytes(),
                &1024i64.to_be_bytes(),
                &[0, 1, 0, 0]
            ]
            .concat()
        );

        // Finishing again changes nothing: it already says all that.
        finish(&path, &carry).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), out);
    }

    #[test]
    fn reads_iphone_metadata() {
        let key = |name: &[u8]| bx(b"mdta", name)[..].to_vec();
        let keys = full(
            b"keys",
            &[&2u32.to_be_bytes()[..], &key(APPLE_PLACE), &key(APPLE_DATE)].concat(),
        );
        let item = |i: u32, text: &[u8]| {
            bx(
                &i.to_be_bytes(),
                &bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], text].concat()),
            )
        };
        let ilst = bx(
            b"ilst",
            &[
                item(1, b"+52.3676+004.9041+001.000/"),
                item(2, b"2026-07-04T11:30:00-0700"),
            ]
            .concat(),
        );
        // QuickTime style: no version and flags on `meta`.
        let meta = bx(b"meta", &[hdlr(b"mdta"), keys, ilst].concat());
        let (file, _) = mp4_with_index_last(&meta);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("IMG.MOV");
        std::fs::write(&path, &file).unwrap();

        let carry = read_carry(&path).unwrap();
        assert_eq!(
            carry.date.unwrap().to_rfc3339(),
            "2026-07-04T11:30:00-07:00"
        );
        assert_eq!(
            carry.location.as_deref(),
            Some("+52.3676+004.9041+001.000/")
        );
        assert_eq!(carry.matrix, None, "upright");
    }

    #[test]
    fn offsets_grow_to_64_bits_only_when_needed() {
        let nodes = parse(&full(
            b"stco",
            &[&1u32.to_be_bytes()[..], &8u32.to_be_bytes()].concat(),
        ));
        // Header, version and flags, count, then the offsets.
        assert_eq!(body_len(&nodes, false), 8 + 8 + 4);
        assert_eq!(body_len(&nodes, true), 8 + 8 + 8);
        let mut out = Vec::new();
        write_node(&nodes[0], &mut out, &|o| o + (1 << 32), true).unwrap();
        assert_eq!(&out[4..8], b"co64");
        assert_eq!(
            u64::from_be_bytes(out[16..24].try_into().unwrap()),
            8 + (1 << 32)
        );
    }
}
