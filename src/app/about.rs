//! The About pane: the version, and every open-source package the app is
//! built from, with its license (from `assets/licenses.json`, written by
//! `devbox run licenses`).

use std::sync::OnceLock;

use iced::widget::{button, column, container, image, row, rule, scrollable, text, text_input};
use iced::{Element, Font, Length};
use serde::Deserialize;

use super::Message;

/// "0.1.0 (64ac0d4)", or just "0.1.0" when built without git.
pub fn version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match env!("PLAKKARD_COMMIT") {
        "" => version.to_string(),
        commit => format!("{version} ({commit})"),
    }
}

#[derive(Debug, Deserialize)]
pub struct Licenses {
    pub packages: Vec<Package>,
    /// License texts, each stored once; files refer to them by index.
    pub texts: Vec<String>,
    /// Packages in Cargo.lock that aren't in the app ("name version"):
    /// dev-only, or for other platforms.
    pub excluded: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct Package {
    pub name: String,
    pub version: String,
    /// The SPDX license expression, e.g. "MIT OR Apache-2.0".
    pub license: String,
    pub repository: String,
    pub files: Vec<LicenseFile>,
}

#[derive(Debug, Deserialize)]
pub struct LicenseFile {
    pub name: String,
    pub text: usize,
}

pub fn licenses() -> &'static Licenses {
    static LICENSES: OnceLock<Licenses> = OnceLock::new();
    LICENSES.get_or_init(|| {
        serde_json::from_str(include_str!("../../assets/licenses.json"))
            .expect("assets/licenses.json is valid")
    })
}

/// The About pane's own state.
#[derive(Debug, Default)]
pub struct About {
    pub filter: String,
    /// The package whose license shows (an index into `packages`).
    pub open: Option<usize>,
}

pub fn view(about: &About) -> Element<'_, Message> {
    let all = licenses();
    let filter = about.filter.trim().to_lowercase();
    let rows = all
        .packages
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            filter.is_empty()
                || p.name.to_lowercase().contains(&filter)
                || p.license.to_lowercase().contains(&filter)
        })
        .map(|(i, p)| package_row(all, i, p, about.open == Some(i)));

    let header = row![
        image(image::Handle::from_bytes(super::icon::PNG))
            .width(72)
            .height(72),
        column![
            text("Plakkard").size(26),
            text(format!("Version {}", version())).size(14),
            text("Builds photo and video galleries from Immich.").size(13),
        ]
        .spacing(4),
    ]
    .spacing(16)
    .align_y(iced::Center);

    container(
        column![
            header,
            rule::horizontal(1),
            text("Open-source software").size(16),
            text(format!(
                "Plakkard is built with these {} open-source packages, and is grateful \
                 to their authors. Click one to read its license.",
                all.packages.len()
            ))
            .size(13),
            text_input("Filter by name or license", &about.filter)
                .on_input(Message::AboutFilter),
            scrollable(column(rows).spacing(2).padding([0, 12]))
                .height(Length::Fill)
                .width(Length::Fill),
            text(
                "Video conversion uses ffmpeg (ffmpeg.org), which is installed \
                 separately and comes with its own license."
            )
            .size(12),
            button("Done").on_press(Message::CloseOverlay),
        ]
        .spacing(12)
        .max_width(720),
    )
    .padding(24)
    .center_x(Length::Fill)
    .into()
}

fn package_row<'a>(
    all: &'a Licenses,
    i: usize,
    p: &'a Package,
    open: bool,
) -> Element<'a, Message> {
    let summary = button(
        row![
            text(&p.name).width(Length::Fill),
            text(&p.version).size(13).width(110),
            text(&p.license).size(13).width(Length::FillPortion(1)),
        ]
        .spacing(8),
    )
    .style(if open {
        button::primary
    } else {
        button::text
    })
    .width(Length::Fill)
    .on_press(Message::AboutToggle(i));
    if !open {
        return summary.into();
    }
    let mut details = column![].spacing(8);
    if !p.repository.is_empty() {
        details = details.push(text(&p.repository).size(12));
    }
    for file in &p.files {
        details = details.push(text(&file.name).size(12));
        details = details.push(
            container(
                text(&all.texts[file.text])
                    .size(11)
                    .font(Font::MONOSPACE),
            )
            .padding(8)
            .width(Length::Fill)
            .style(container::bordered_box),
        );
    }
    column![summary, container(details).padding([6, 8])].into()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// Every package in Cargo.lock is either listed or knowingly left out,
    /// at the version Cargo.lock has: else run `devbox run licenses`.
    #[test]
    fn the_list_matches_cargo_lock() {
        let lock = include_str!("../../Cargo.lock");
        let mut locked = BTreeSet::new();
        let mut name = None;
        for line in lock.lines() {
            if let Some(n) = line.strip_prefix("name = ") {
                name = Some(n.trim_matches('"').to_string());
            } else if let Some(v) = line.strip_prefix("version = ")
                && let Some(n) = name.take()
                && n != "plakkard"
            {
                locked.insert(format!("{n} {}", v.trim_matches('"')));
            }
        }
        let all = licenses();
        let mut known: BTreeSet<String> = all.excluded.iter().cloned().collect();
        known.extend(all.packages.iter().map(|p| format!("{} {}", p.name, p.version)));
        let new: Vec<_> = locked.difference(&known).collect();
        let gone: Vec<_> = known.difference(&locked).collect();
        assert!(
            new.is_empty() && gone.is_empty(),
            "assets/licenses.json is out of date; run `devbox run licenses`.\n\
             New: {new:?}\nGone: {gone:?}"
        );
        // Every listed package has its license text.
        for p in &all.packages {
            assert!(!p.files.is_empty(), "{} has no license text", p.name);
            assert!(p.files.iter().all(|f| f.text < all.texts.len()));
        }
    }

    #[test]
    fn version_has_the_package_version() {
        assert!(version().starts_with(env!("CARGO_PKG_VERSION")));
    }
}
