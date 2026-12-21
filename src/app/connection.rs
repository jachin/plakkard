//! The Immich connection screen: server URL + API key, tested before saving.

use iced::widget::{button, column, container, row, text, text_input};
use iced::{Element, Length, Task};

use crate::immich::{self, Client, ServerVersion, User};
use crate::settings::{self, Settings};

/// A verified connection to an Immich server.
#[derive(Debug, Clone)]
pub struct Connected {
    pub client: Client,
    pub user: User,
    pub version: ServerVersion,
}

impl Connected {
    pub fn describe(&self) -> String {
        format!(
            "Connected to {} as {} (Immich {})",
            self.client.server_url(),
            self.user.display_name(),
            self.version
        )
    }
}

/// Checks the server is reachable and the key works.
pub async fn connect(server_url: String, api_key: String) -> Result<Connected, String> {
    let client = Client::new(&server_url, &api_key).map_err(|e| e.to_string())?;
    let version = client.version().await.map_err(|e| e.to_string())?;
    let user = client.me().await.map_err(|e| e.to_string())?;
    Ok(Connected {
        client,
        user,
        version,
    })
}

/// Connects with the saved settings, if there are any.
#[cfg(not(test))]
pub fn connect_saved(settings: &Settings) -> Option<Task<Result<Connected, String>>> {
    let url = settings.server_url.clone()?;
    let key = settings::api_key(&url)?;
    Some(Task::perform(connect(url, key), |r| r))
}

#[derive(Debug, Clone)]
pub enum Message {
    UrlChanged(String),
    KeyChanged(String),
    Test,
    Tested(Result<Connected, String>),
}

pub enum Event {
    None,
    /// A connection was verified and saved.
    Connected(Connected),
}

pub struct ConnectionView {
    url: String,
    key: String,
    has_stored_key: bool,
    testing: bool,
    status: Option<Result<String, String>>,
}

impl ConnectionView {
    pub fn new(settings: &Settings, current: Option<&Connected>) -> Self {
        let url = settings.server_url.clone().unwrap_or_default();
        let has_stored_key = !url.is_empty() && settings::api_key(&url).is_some();
        Self {
            url,
            key: String::new(),
            has_stored_key,
            testing: false,
            status: current.map(|c| Ok(c.describe())),
        }
    }

    pub fn update(&mut self, message: Message) -> (Task<Message>, Event) {
        match message {
            Message::UrlChanged(u) => {
                self.url = u;
                self.has_stored_key = false;
            }
            Message::KeyChanged(k) => self.key = k,
            Message::Test => {
                let url = match immich::normalize_server_url(&self.url) {
                    Ok(u) => u,
                    Err(e) => {
                        self.status = Some(Err(e.to_string()));
                        return (Task::none(), Event::None);
                    }
                };
                let key = if self.key.trim().is_empty() {
                    match settings::api_key(&url) {
                        Some(k) => k,
                        None => {
                            self.status = Some(Err("Enter an API key.".into()));
                            return (Task::none(), Event::None);
                        }
                    }
                } else {
                    self.key.trim().to_string()
                };
                self.testing = true;
                self.status = None;
                return (
                    Task::perform(connect(url, key), Message::Tested),
                    Event::None,
                );
            }
            Message::Tested(result) => {
                self.testing = false;
                match result {
                    Ok(connected) => {
                        let url = connected.client.server_url().to_string();
                        let saved = save(&url, self.key.trim());
                        self.status = Some(match &saved {
                            Ok(()) => Ok(connected.describe()),
                            Err(e) => Err(format!("Connected, but saving failed: {e}")),
                        });
                        if saved.is_ok() {
                            self.url = url;
                            self.key.clear();
                            self.has_stored_key = true;
                            return (Task::none(), Event::Connected(connected));
                        }
                    }
                    Err(e) => self.status = Some(Err(e)),
                }
            }
        }
        (Task::none(), Event::None)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let key_placeholder = if self.has_stored_key {
            if cfg!(windows) {
                "Stored in Credential Manager (leave blank to keep)"
            } else {
                "Stored in keychain (leave blank to keep)"
            }
        } else {
            "API key"
        };
        let can_test = !self.testing && !self.url.trim().is_empty();
        let status: Element<'_, Message> = match &self.status {
            None if self.testing => text("Connecting…").into(),
            None => text("").into(),
            Some(Ok(s)) => container(text(s))
                .style(container::success)
                .padding(8)
                .into(),
            Some(Err(e)) => container(text(e))
                .style(container::danger)
                .padding(8)
                .into(),
        };
        column![
            text("Immich connection").size(22),
            text("Server URL").size(13),
            text_input("https://photos.example.com", &self.url)
                .on_input(Message::UrlChanged)
                .on_submit_maybe(can_test.then_some(Message::Test)),
            text("API key").size(13),
            text_input(key_placeholder, &self.key)
                .secure(true)
                .on_input(Message::KeyChanged)
                .on_submit_maybe(can_test.then_some(Message::Test)),
            text(format!(
                "Create a key in Immich under Account Settings → API Keys. It needs these \
                 permissions: {}. Each person uses their own key; it's kept in this computer's \
                 {}, never in the gallery.",
                immich::REQUIRED_PERMISSIONS.join(", "),
                crate::settings::KEY_STORE,
            ))
            .size(12),
            row![button("Test and save").on_press_maybe(can_test.then_some(Message::Test))],
            status,
        ]
        .spacing(10)
        .max_width(560)
        .width(Length::Fill)
        .into()
    }
}

fn save(server_url: &str, new_key: &str) -> Result<(), String> {
    if !new_key.is_empty() {
        settings::set_api_key(server_url, new_key)?;
    }
    Settings::update(|s| s.server_url = Some(server_url.to_string())).map(|_| ())
}
