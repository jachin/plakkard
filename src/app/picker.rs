//! The Immich asset picker: browse recent assets or an album, or run a smart
//! search, and select photos/videos to add to the current folder.

use std::collections::{HashMap, HashSet};

use iced::widget::{
    button, column, container, image, row, rule, scrollable, space, text, text_input,
};
use iced::{ContentFit, Element, Length, Task};

use crate::immich::{Album, Asset, AssetPage, AssetQuery, AssetType, Client};

const TILE: f32 = 132.0;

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
    SelectAllShown,
    ClearSelection,
    AddSelected,
    Cancel,
}

pub enum Event {
    None,
    Cancel,
    /// Add these assets, in the order shown.
    Add(Vec<Asset>),
}

pub struct PickerView {
    client: Client,
    target_folder: String,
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
}

impl PickerView {
    pub fn new(
        client: Client,
        target_folder: String,
        in_gallery: HashSet<String>,
    ) -> (Self, Task<Message>) {
        let mut view = Self {
            client,
            target_folder,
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
                        Task::batch(fetch)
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
                if !self.selected.remove(&id) {
                    self.selected.insert(id);
                }
                Task::none()
            }
            Message::SelectAllShown => {
                self.selected
                    .extend(self.assets.iter().map(|a| a.id.clone()));
                Task::none()
            }
            Message::ClearSelection => {
                self.selected.clear();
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
            Message::Cancel => return (Task::none(), Event::Cancel),
        };
        (task, Event::None)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let n = self.selected.len();
        let folder = if self.target_folder.is_empty() {
            "the gallery root".to_string()
        } else {
            format!("“{}”", self.target_folder)
        };
        let header = row![
            text("Add from Immich").size(20),
            text_input("Smart search (e.g. “sunset on the lake”)", &self.search)
                .on_input(Message::SearchChanged)
                .on_submit(Message::SearchSubmit)
                .width(Length::Fill),
            button("Search").on_press(Message::SearchSubmit),
        ]
        .spacing(10)
        .align_y(iced::Center);

        let footer = row![
            button("Select all shown")
                .style(button::secondary)
                .on_press(Message::SelectAllShown),
            button("Clear")
                .style(button::secondary)
                .on_press_maybe((n > 0).then_some(Message::ClearSelection)),
            space::horizontal(),
            button("Cancel")
                .style(button::secondary)
                .on_press(Message::Cancel),
            button(text(format!("Add {n} to {folder}")))
                .on_press_maybe((n > 0).then_some(Message::AddSelected)),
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
