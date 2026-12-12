//! The Immich tab: browse recent assets or an album, or run a smart search,
//! and select photos/videos to add to a folder of the gallery.

use std::collections::{HashMap, HashSet};

use iced::widget::{
    button, column, container, image, pick_list, row, rule, scrollable, space, text, text_input,
};
use iced::{ContentFit, Element, Length, Task};

use crate::immich::{Album, Asset, AssetPage, AssetQuery, AssetType, Client};

use super::project_view::FolderChoice;

const TILE: f32 = 132.0;

/// The most assets that can be selected at once.
pub const MAX_SELECTION: usize = 1000;

#[derive(Debug, Clone)]
pub enum Message {
    AlbumsLoaded(Result<Vec<Album>, String>),
    SelectSource(AssetQuery),
    SearchChanged(String),
    SearchSubmit,
    PageLoaded {
        query: AssetQuery,
        page: u32,
        result: Result<AssetPage, String>,
    },
    LoadMore,
    Thumbnail(String, Result<Vec<u8>, String>),
    Toggle(String),
    /// Select everything in the album or search, loading the rest of it.
    SelectAll,
    ClearSelection,
    AddSelected,
    /// The folder to add to was changed in the footer.
    Destination(FolderChoice),
    ShowConnection,
}

pub enum Event {
    None,
    /// Add these assets, in the order shown, to the current folder.
    Add(Vec<Asset>),
    /// Make this folder the current one.
    Destination(String),
    ShowConnection,
}

pub struct PickerView {
    client: Client,
    albums: Option<Result<Vec<Album>, String>>,
    source: AssetQuery,
    search: String,
    assets: Vec<Asset>,
    next_page: Option<u32>,
    loading: bool,
    load_error: Option<String>,
    thumbnails: HashMap<String, image::Handle>,
    selected: HashSet<String>,
    /// Asset IDs already somewhere in this gallery.
    in_gallery: HashSet<String>,
    /// "Select all" is loading the rest of the source, page by page.
    selecting_all: bool,
    /// Why the last selection didn't happen (too many).
    selection_error: Option<String>,
}

impl PickerView {
    pub fn new(client: Client, in_gallery: HashSet<String>) -> (Self, Task<Message>) {
        let mut view = Self {
            client,
            albums: None,
            source: AssetQuery::Recent,
            search: String::new(),
            assets: Vec::new(),
            next_page: None,
            loading: false,
            load_error: None,
            thumbnails: HashMap::new(),
            selected: HashSet::new(),
            in_gallery,
            selecting_all: false,
            selection_error: None,
        };
        let client = view.client.clone();
        let albums = Task::perform(async move { client.albums().await }, |r| {
            Message::AlbumsLoaded(r.map_err(|e| e.to_string()))
        });
        let first = view.load(AssetQuery::Recent, 1);
        (view, Task::batch([albums, first]))
    }

    fn load(&mut self, query: AssetQuery, page: u32) -> Task<Message> {
        if page == 1 {
            self.assets.clear();
            self.next_page = None;
        }
        self.source = query.clone();
        self.loading = true;
        self.load_error = None;
        let client = self.client.clone();
        Task::perform(
            async move {
                let result = client.search(&query, page).await.map_err(|e| e.to_string());
                (query, page, result)
            },
            |(query, page, result)| Message::PageLoaded {
                query,
                page,
                result,
            },
        )
    }

    pub fn update(&mut self, message: Message) -> (Task<Message>, Event) {
        let task = match message {
            Message::AlbumsLoaded(r) => {
                self.albums = Some(r);
                Task::none()
            }
            Message::SelectSource(q) => {
                self.selecting_all = false;
                self.selection_error = None;
                if q != AssetQuery::Recent {
                    self.search.clear();
                }
                self.load(q, 1)
            }
            Message::SearchChanged(s) => {
                self.search = s;
                Task::none()
            }
            Message::SearchSubmit => {
                self.selecting_all = false;
                self.selection_error = None;
                let q = self.search.trim();
                if q.is_empty() {
                    self.load(AssetQuery::Recent, 1)
                } else {
                    self.load(AssetQuery::Smart(q.to_string()), 1)
                }
            }
            Message::LoadMore => match self.next_page {
                Some(p) if !self.loading => self.load(self.source.clone(), p),
                _ => Task::none(),
            },
            Message::PageLoaded {
                query,
                page,
                result,
            } => {
                // Ignore late answers for a source the user has left.
                if query != self.source {
                    return (Task::none(), Event::None);
                }
                self.loading = false;
                if result.is_err() {
                    self.selecting_all = false;
                }
                match result {
                    Ok(p) => {
                        if page == 1 {
                            self.assets.clear();
                        }
                        self.next_page = p.next_page;
                        let fetch = p
                            .items
                            .iter()
                            .filter(|a| !self.thumbnails.contains_key(&a.id))
                            .map(|a| {
                                let client = self.client.clone();
                                let id = a.id.clone();
                                Task::perform(
                                    async move {
                                        let r = client.thumbnail(&id).await;
                                        (id, r.map_err(|e| e.to_string()))
                                    },
                                    |(id, r)| Message::Thumbnail(id, r),
                                )
                            })
                            .collect::<Vec<_>>();
                        self.assets.extend(p.items);
                        Task::batch([Task::batch(fetch), self.continue_select_all()])
                    }
                    Err(e) => {
                        self.load_error = Some(e);
                        Task::none()
                    }
                }
            }
            Message::Thumbnail(id, Ok(bytes)) => {
                self.thumbnails.insert(id, image::Handle::from_bytes(bytes));
                Task::none()
            }
            Message::Thumbnail(_, Err(_)) => Task::none(),
            Message::Toggle(id) => {
                self.selection_error = None;
                if !self.selected.remove(&id) {
                    if self.selected.len() >= MAX_SELECTION {
                        self.selection_error = Some(too_many(self.selected.len() + 1));
                    } else {
                        self.selected.insert(id);
                    }
                }
                Task::none()
            }
            Message::SelectAll => self.start_select_all(),
            Message::ClearSelection => {
                self.selected.clear();
                self.selection_error = None;
                Task::none()
            }
            Message::AddSelected => {
                let picked = self
                    .assets
                    .iter()
                    .filter(|a| self.selected.contains(&a.id))
                    .cloned()
                    .collect();
                return (Task::none(), Event::Add(picked));
            }
            Message::Destination(folder) => {
                return (Task::none(), Event::Destination(folder.key));
            }
            Message::ShowConnection => return (Task::none(), Event::ShowConnection),
        };
        (task, Event::None)
    }

    /// "Select all": everything in the source that isn't in the gallery
    /// yet, on top of what's selected. Loads the remaining pages first;
    /// gives up, selecting nothing, as soon as it would be too many.
    fn start_select_all(&mut self) -> Task<Message> {
        self.selection_error = None;
        // An album's size is known up front: no need to load it to say no.
        if let AssetQuery::Album(id) = &self.source
            && let Some(Ok(albums)) = &self.albums
            && let Some(album) = albums.iter().find(|a| a.id == *id)
            && album.asset_count as usize > MAX_SELECTION + self.in_gallery.len()
        {
            self.selection_error = Some(too_many(album.asset_count as usize));
            return Task::none();
        }
        self.selecting_all = true;
        self.continue_select_all()
    }

    /// Next step of "Select all", after a page has loaded.
    fn continue_select_all(&mut self) -> Task<Message> {
        if !self.selecting_all {
            return Task::none();
        }
        let total = self.would_select();
        if total > MAX_SELECTION {
            self.selecting_all = false;
            self.selection_error = Some(too_many_at_least(total, self.next_page.is_some()));
            return Task::none();
        }
        match self.next_page {
            Some(page) if !self.loading => self.load(self.source.clone(), page),
            Some(_) => Task::none(), // a page is on its way
            None => {
                self.selecting_all = false;
                let new: Vec<String> = self.selectable().map(|a| a.id.clone()).collect();
                self.selected.extend(new);
                Task::none()
            }
        }
    }

    /// Loaded assets "Select all" takes: those not in the gallery already.
    fn selectable(&self) -> impl Iterator<Item = &Asset> {
        self.assets
            .iter()
            .filter(|a| !self.in_gallery.contains(&a.id))
    }

    /// How many would be selected after selecting all that's loaded.
    fn would_select(&self) -> usize {
        let extra = self
            .selectable()
            .filter(|a| !self.selected.contains(&a.id))
            .count();
        self.selected.len() + extra
    }

    /// What's in the gallery changed (an import finished).
    pub fn set_in_gallery(&mut self, in_gallery: HashSet<String>) {
        self.in_gallery = in_gallery;
    }

    /// The selection went off to be imported.
    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.selection_error = None;
    }

    /// `folders`: where the selection can go, `current` being where it goes.
    /// `can_add`: the gallery can take more right now (editable, not
    /// importing already).
    pub fn view(
        &self,
        folders: Vec<FolderChoice>,
        current: Option<FolderChoice>,
        can_add: bool,
    ) -> Element<'_, Message> {
        let n = self.selected.len();
        let header = row![
            text_input("Smart search (e.g. “sunset on the lake”)", &self.search)
                .on_input(Message::SearchChanged)
                .on_submit(Message::SearchSubmit)
                .width(Length::Fill),
            button("Search").on_press(Message::SearchSubmit),
            button("Connection…")
                .style(button::secondary)
                .on_press(Message::ShowConnection),
        ]
        .spacing(10)
        .align_y(iced::Center);

        let status: Element<'_, Message> = match &self.selection_error {
            _ if self.selecting_all => text(format!("Selecting… {} loaded", self.assets.len()))
                .size(13)
                .into(),
            Some(e) => container(text(e).size(13))
                .padding([4, 8])
                .style(container::danger)
                .into(),
            None => space::horizontal().width(0).into(),
        };
        let can_select_all = !self.selecting_all && !self.assets.is_empty();
        let footer = row![
            button("Select all")
                .style(button::secondary)
                .on_press_maybe(can_select_all.then_some(Message::SelectAll)),
            button("Clear")
                .style(button::secondary)
                .on_press_maybe((n > 0).then_some(Message::ClearSelection)),
            status,
            space::horizontal(),
            text("Add to").size(13),
            pick_list(folders, current, Message::Destination).width(220),
            button(text(format!("Add {n}"))).on_press_maybe(
                (n > 0 && can_add && !self.selecting_all).then_some(Message::AddSelected)
            ),
        ]
        .spacing(8)
        .align_y(iced::Center);

        column![
            header,
            rule::horizontal(1),
            row![
                container(self.sources()).width(220),
                rule::vertical(1),
                self.grid(),
            ]
            .spacing(10)
            .height(Length::Fill),
            rule::horizontal(1),
            footer,
        ]
        .spacing(10)
        .padding(12)
        .into()
    }

    fn sources(&self) -> Element<'_, Message> {
        let source_button = |label: String, query: AssetQuery| {
            let style = if self.source == query {
                button::primary
            } else {
                button::text
            };
            button(text(label))
                .style(style)
                .width(Length::Fill)
                .on_press(Message::SelectSource(query))
                .into()
        };
        let mut items: Vec<Element<'_, Message>> =
            vec![source_button("Recent".into(), AssetQuery::Recent)];
        items.push(text("Albums").size(13).into());
        match &self.albums {
            None => items.push(text("Loading…").size(12).into()),
            Some(Err(e)) => items.push(text(format!("Couldn't load albums: {e}")).size(12).into()),
            Some(Ok(albums)) => items.extend(albums.iter().map(|a| {
                source_button(
                    format!("{} ({})", a.album_name, a.asset_count),
                    AssetQuery::Album(a.id.clone()),
                )
            })),
        }
        scrollable(column(items).spacing(2))
            .height(Length::Fill)
            .into()
    }

    fn grid(&self) -> Element<'_, Message> {
        if let Some(e) = &self.load_error {
            return container(text(format!("Couldn't load assets: {e}")))
                .style(container::danger)
                .padding(10)
                .width(Length::Fill)
                .into();
        }
        if self.assets.is_empty() {
            let msg = if self.loading {
                "Loading…"
            } else {
                "Nothing here."
            };
            return container(text(msg)).width(Length::Fill).into();
        }
        let tiles = self.assets.iter().map(|a| self.tile(a));
        let mut content = column![row(tiles).spacing(8).wrap()].spacing(12);
        if self.next_page.is_some() {
            content = content.push(
                button(if self.loading {
                    "Loading…"
                } else {
                    "Load more"
                })
                .style(button::secondary)
                .on_press_maybe((!self.loading).then_some(Message::LoadMore)),
            );
        }
        scrollable(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn tile<'a>(&'a self, asset: &'a Asset) -> Element<'a, Message> {
        let picture: Element<'a, Message> = match self.thumbnails.get(&asset.id) {
            Some(handle) => image(handle.clone())
                .width(TILE)
                .height(TILE)
                .content_fit(ContentFit::Cover)
                .into(),
            None => container(text("…"))
                .center(TILE)
                .style(container::bordered_box)
                .into(),
        };
        let mut badges = Vec::new();
        if asset.kind == AssetType::Video {
            badges.push("Video");
        }
        if self.in_gallery.contains(&asset.id) {
            badges.push("In gallery");
        }
        let selected = self.selected.contains(&asset.id);
        button(
            column![
                picture,
                text(&asset.original_file_name).size(11),
                text(badges.join(" · ")).size(10),
            ]
            .spacing(3)
            .width(TILE),
        )
        .style(if selected {
            button::primary
        } else {
            button::text
        })
        .padding(4)
        .on_press(Message::Toggle(asset.id.clone()))
        .into()
    }
}

fn too_many(n: usize) -> String {
    format!(
        "That would be {n} selected; you can add at most {MAX_SELECTION} at once. \
         Nothing more was selected."
    )
}

fn too_many_at_least(n: usize, more: bool) -> String {
    if more {
        format!(
            "There are more than {MAX_SELECTION} here; you can add at most {MAX_SELECTION} \
             at once. Nothing more was selected."
        )
    } else {
        too_many(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(i: usize) -> Asset {
        serde_json::from_value(serde_json::json!({
            "id": format!("a{i}"),
            "type": "IMAGE",
            "originalFileName": format!("IMG_{i:04}.jpg"),
            "checksum": "x",
        }))
        .unwrap()
    }

    fn picker(in_gallery: &[usize]) -> PickerView {
        let client = Client::new("http://127.0.0.1:9", "test-key").unwrap();
        let in_gallery = in_gallery.iter().map(|i| format!("a{i}")).collect();
        PickerView::new(client, in_gallery).0
    }

    /// The answer to a page request (the request itself never runs in tests).
    fn page(view: &mut PickerView, page: u32, ids: std::ops::Range<usize>, more: bool) {
        let query = view.source.clone();
        let result = Ok(AssetPage {
            items: ids.map(asset).collect(),
            next_page: more.then_some(page + 1),
        });
        let _ = view.update(Message::PageLoaded {
            query,
            page,
            result,
        });
    }

    #[test]
    fn select_all_loads_the_rest_and_skips_whats_in_the_gallery() {
        let mut view = picker(&[1]);
        page(&mut view, 1, 0..60, true);
        let _ = view.update(Message::SelectAll);
        assert!(view.selecting_all && view.loading, "asks for page 2");
        assert!(view.selected.is_empty());
        page(&mut view, 2, 60..100, false);
        assert!(!view.selecting_all);
        assert_eq!(
            view.selected.len(),
            99,
            "all but a1, already in the gallery"
        );
        assert!(view.selection_error.is_none());
    }

    #[test]
    fn more_than_the_limit_selects_nothing() {
        let mut view = picker(&[]);
        let _ = view.update(Message::Toggle("a0".into()));
        page(&mut view, 1, 0..600, true);
        let _ = view.update(Message::SelectAll);
        page(&mut view, 2, 600..1200, true);
        assert!(!view.selecting_all, "stops once it's too many");
        assert_eq!(
            view.selected.len(),
            1,
            "the earlier selection is kept, nothing added"
        );
        assert!(view.selection_error.as_ref().unwrap().contains("1000"));

        // Exactly the limit is fine.
        let mut view = picker(&[]);
        page(&mut view, 1, 0..MAX_SELECTION, false);
        let _ = view.update(Message::SelectAll);
        assert_eq!(view.selected.len(), MAX_SELECTION);
        // One more by hand isn't.
        let _ = view.update(Message::Toggle("extra".into()));
        assert_eq!(view.selected.len(), MAX_SELECTION);
        assert!(view.selection_error.is_some());
    }

    #[test]
    fn a_big_album_is_refused_without_loading_it() {
        let mut view = picker(&[]);
        let albums = serde_json::from_value(serde_json::json!([
            {"id": "big", "albumName": "Everything", "assetCount": 5000}
        ]))
        .unwrap();
        let _ = view.update(Message::AlbumsLoaded(Ok(albums)));
        let _ = view.update(Message::SelectSource(AssetQuery::Album("big".into())));
        page(&mut view, 1, 0..60, true);
        let _ = view.update(Message::SelectAll);
        assert!(!view.selecting_all && !view.loading);
        assert!(view.selected.is_empty());
        assert!(view.selection_error.as_ref().unwrap().contains("5000"));
    }
}
