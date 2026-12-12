//! File names from captions: `2026-07-04-sunset-over-the-lake.jpg`.
//!
//! A picture's name is the day it was taken, then its caption made safe for
//! a URL (see [`slug`]). Without a caption, the name it came with is used
//! (Immich's original name, or the file's own). Two pictures in a folder
//! that would get the same name are numbered: `-2`, `-3`….

use std::collections::HashSet;

use super::gallery::Item;

/// The longest a name's text part gets (the date and number come on top).
const MAX_SLUG: usize = 60;

/// `text` made safe for a URL: letters with accents and other scripts become
/// plain ASCII ("Café" → "cafe"), everything is lower case, `&` is "and",
/// apostrophes go, and anything else that isn't a letter or digit (spaces,
/// punctuation, `/ ? # % +`…) becomes one dash between words.
pub fn slug(text: &str) -> String {
    let ascii = deunicode::deunicode(text);
    let mut out = String::new();
    for c in ascii.chars() {
        match c {
            c if c.is_ascii_alphanumeric() => out.push(c.to_ascii_lowercase()),
            '\'' | '`' => {}
            '&' => {
                if !out.is_empty() && !out.ends_with('-') {
                    out.push('-');
                }
                out.push_str("and-");
            }
            _ => {
                if !out.is_empty() && !out.ends_with('-') {
                    out.push('-');
                }
            }
        }
    }
    let out = out.trim_end_matches('-');
    if out.len() <= MAX_SLUG {
        return out.to_string();
    }
    // Cut at a word if there's one near the limit.
    let cut = &out[..MAX_SLUG];
    match cut.rfind('-') {
        Some(i) if i > MAX_SLUG / 2 => cut[..i].to_string(),
        _ => cut.trim_end_matches('-').to_string(),
    }
}

/// The name, without number or extension, that `item` (now called
/// `current`) should have.
pub fn base_name(item: &Item, current: &str) -> String {
    let date = item.taken_at.map(|d| d.format("%Y-%m-%d").to_string());
    let (current_stem, _) = split_ext(current);
    let text = if !item.caption.trim().is_empty() {
        slug(&item.caption)
    } else if let Some(link) = &item.immich {
        slug(split_ext(&link.original_file_name).0)
    } else {
        // A file put in by hand: its own name, less a date we put there.
        let stem = date
            .as_deref()
            .and_then(|d| current_stem.strip_prefix(d))
            .map(|s| s.trim_start_matches('-'))
            .unwrap_or(current_stem);
        slug(stem)
    };
    match (date, text.is_empty()) {
        (Some(d), true) => d,
        (Some(d), false) => format!("{d}-{text}"),
        (None, true) => "picture".to_string(),
        (None, false) => text,
    }
}

/// Splits off the extension: ("IMG_1", Some("HEIC")).
fn split_ext(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    }
}

/// The names the pictures of one folder should have. `pictures` are
/// (current name, item) in the folder's order; `taken` are other names in
/// the folder that must not be used (sub-folders, other files), lower case.
/// Returns (current name, new name) for each that changes.
///
/// A picture keeps its name if that is already right, so names don't
/// shuffle when pictures are reordered (a number is only right while another
/// picture here has the same caption). The others get the first free name,
/// in folder order. Names are compared
/// ignoring case, as macOS and Windows do.
pub fn plan(pictures: &[(&str, &Item)], taken: &HashSet<String>) -> Vec<(String, String)> {
    let mut used: HashSet<String> = taken.clone();
    let wanted: Vec<(String, String)> = pictures
        .iter()
        .map(|(name, item)| {
            let ext = split_ext(name).1.unwrap_or("jpg").to_ascii_lowercase();
            (base_name(item, name), ext)
        })
        .collect();
    let mut keep = vec![false; pictures.len()];
    for (i, ((name, _), (base, ext))) in pictures.iter().zip(&wanted).enumerate() {
        // A number only while another picture here wants the same name.
        let shared = wanted.iter().filter(|(b, _)| b == base).count() > 1;
        let fits = name
            .strip_suffix(&format!(".{ext}"))
            .and_then(|stem| stem.strip_prefix(base.as_str()))
            .is_some_and(|rest| {
                rest.is_empty()
                    || (shared
                        && rest
                            .strip_prefix('-')
                            .and_then(|n| n.parse::<u32>().ok())
                            .is_some_and(|n| n >= 2 && !rest.starts_with("-0")))
            });
        if fits && used.insert(name.to_lowercase()) {
            keep[i] = true;
        }
    }
    let mut changes = Vec::new();
    for (i, ((name, _), (base, ext))) in pictures.iter().zip(&wanted).enumerate() {
        if keep[i] {
            continue;
        }
        let new = (1..)
            .map(|n| match n {
                1 => format!("{base}.{ext}"),
                n => format!("{base}-{n}.{ext}"),
            })
            .find(|candidate| used.insert(candidate.to_lowercase()))
            .expect("some number is free");
        if new != *name {
            changes.push((name.to_string(), new));
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::gallery::ImmichLink;

    #[test]
    fn slugs_are_safe_in_urls() {
        assert_eq!(slug("Sunset over the lake"), "sunset-over-the-lake");
        assert_eq!(
            slug("  Grandma's 80th birthday!  "),
            "grandmas-80th-birthday"
        );
        assert_eq!(slug("Café — crème brûlée"), "cafe-creme-brulee");
        assert_eq!(slug("Mom & Dad"), "mom-and-dad");
        assert_eq!(slug("a/b?c#d%e+f=g"), "a-b-c-d-e-f-g");
        assert_eq!(slug("IMG_1234"), "img-1234");
        assert_eq!(slug("Zürich, 東京"), "zurich-dong-jing");
        assert_eq!(slug("!!!"), "");
        let long = slug(&"word ".repeat(30));
        assert!(long.len() <= MAX_SLUG && long.ends_with("word"), "{long}");
    }

    fn item(caption: &str, date: Option<&str>) -> Item {
        Item {
            caption: caption.into(),
            taken_at: date.map(|d| chrono::DateTime::parse_from_rfc3339(d).unwrap()),
            ..Default::default()
        }
    }

    #[test]
    fn names_come_from_the_date_and_caption() {
        let day = Some("2026-07-04T23:30:00-05:00");
        // The day it was taken there, not in UTC.
        assert_eq!(
            base_name(&item("Fireworks!", day), "x.jpg"),
            "2026-07-04-fireworks"
        );
        assert_eq!(base_name(&item("Fireworks", None), "x.jpg"), "fireworks");
        // No caption: Immich's name for it…
        let mut from_immich = item("", day);
        from_immich.immich = Some(ImmichLink {
            asset_id: "a".into(),
            checksum: "c".into(),
            original_file_name: "IMG_0042.HEIC".into(),
        });
        assert_eq!(
            base_name(&from_immich, "IMG_0042.jpg"),
            "2026-07-04-img-0042"
        );
        // …or its own, without adding the date twice.
        assert_eq!(
            base_name(&item("", day), "Beach Day.JPG"),
            "2026-07-04-beach-day"
        );
        assert_eq!(
            base_name(&item("", day), "2026-07-04-beach-day.jpg"),
            "2026-07-04-beach-day"
        );
        assert_eq!(base_name(&item("", None), "!!.jpg"), "picture");
    }

    #[test]
    fn plans_unique_names() {
        let day = Some("2026-07-04T12:00:00+00:00");
        let sunset = item("Sunset", day);
        let lake = item("Lake", day);
        let none = item("", None);
        let taken = HashSet::from(["2026-07-04-lake.jpg".to_string()]);
        let plan = plan(
            &[
                ("IMG_1.jpg", &sunset),
                ("IMG_2.JPG", &sunset),
                ("2026-07-04-sunset-3.jpg", &sunset),
                ("IMG_4.jpg", &lake),
                ("clip.MP4", &none),
            ],
            &taken,
        );
        assert_eq!(
            plan,
            [
                ("IMG_1.jpg".into(), "2026-07-04-sunset.jpg".into()),
                ("IMG_2.JPG".into(), "2026-07-04-sunset-2.jpg".into()),
                // A sub-folder or other file has the plain name.
                ("IMG_4.jpg".into(), "2026-07-04-lake-2.jpg".into()),
                ("clip.MP4".into(), "clip.mp4".into()),
            ] as [(String, String); 4]
        );
    }

    #[test]
    fn right_names_stay_put() {
        let a = item("Sunset", None);
        // Already named; reordered: nobody moves.
        let names = [("sunset-2.jpg", &a), ("sunset.jpg", &a)];
        assert!(plan(&names, &HashSet::new()).is_empty());
        // The plain one was removed: the number goes.
        assert_eq!(
            plan(&[("sunset-2.jpg", &a)], &HashSet::new()),
            [("sunset-2.jpg".to_string(), "sunset.jpg".to_string())]
        );
        // Caption changed: renamed.
        let b = item("Sunrise", None);
        assert_eq!(
            plan(&[("sunset.jpg", &b)], &HashSet::new()),
            [("sunset.jpg".to_string(), "sunrise.jpg".to_string())]
        );
        // "sunset-0", "sunset-1" and "sunsets" aren't numbered versions of it.
        for odd in [
            "sunset-0.jpg",
            "sunset-1.jpg",
            "sunsets.jpg",
            "sunset-02.jpg",
        ] {
            assert_eq!(
                plan(&[(odd, &a)], &HashSet::new())[0].1,
                "sunset.jpg",
                "{odd}"
            );
        }
    }
}
