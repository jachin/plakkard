//! A small hand-written client for the parts of the Immich REST API we need.
//!
//! Written against Immich v3.4.2's OpenAPI spec. Searches use the page-based
//! `search/metadata` fields (`page`, `size`, `albumIds`, ...): they are marked
//! deprecated in 3.4 in favour of `filter` + `cursor`, but they also work on
//! older servers and are still present in 4.0. Swap here when they go away.
//!
//! API key permissions used: `user.read`, `album.read`, `asset.read`,
//! `asset.view` (thumbnails), `asset.download` (originals and full-size).

use std::path::Path;

use futures_util::StreamExt;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use url::Url;

/// The permissions an API key needs, for showing to the user.
pub const REQUIRED_PERMISSIONS: &[&str] = &[
    "user.read",
    "album.read",
    "asset.read",
    "asset.view",
    "asset.download",
];

#[derive(Debug, thiserror::Error)]
pub enum ImmichError {
    #[error("invalid server URL: {0}")]
    BadUrl(String),
    #[error("the API key was rejected (check it exists and has the required permissions)")]
    Unauthorized,
    #[error("the API key is missing a permission: {0}")]
    Forbidden(String),
    #[error("Immich returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("couldn't reach Immich: {0}")]
    Http(#[from] reqwest::Error),
    #[error("writing the download failed: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    /// Base URL of the API, always ending in `/api/`.
    api: Url,
    /// The server URL as the user should see and store it (no `/api`).
    server_url: String,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the API key.
        f.debug_struct("Client")
            .field("server_url", &self.server_url)
            .finish()
    }
}

/// Turns what a user types (`photos.example.com`, `https://host/`,
/// `https://host/api`) into the server URL we store, without `/api`.
pub fn normalize_server_url(input: &str) -> Result<String, ImmichError> {
    let trimmed = input.trim();
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let mut url = Url::parse(&with_scheme).map_err(|e| ImmichError::BadUrl(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(ImmichError::BadUrl(format!(
            "{trimmed:?} is not an http(s) URL"
        )));
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/');
    let path = path.strip_suffix("/api").unwrap_or(path).to_string();
    url.set_path(&path);
    Ok(url.as_str().trim_end_matches('/').to_string())
}

impl Client {
    pub fn new(server_url: &str, api_key: &str) -> Result<Self, ImmichError> {
        let server_url = normalize_server_url(server_url)?;
        let api = Url::parse(&format!("{server_url}/api/"))
            .map_err(|e| ImmichError::BadUrl(e.to_string()))?;

        let mut key = HeaderValue::from_str(api_key.trim())
            .map_err(|_| ImmichError::BadUrl("API key contains invalid characters".into()))?;
        key.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", key);

        let http = reqwest::Client::builder()
            .default_headers(headers)
            .user_agent(concat!("plakkard/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()?;
        Ok(Self {
            http,
            api,
            server_url,
        })
    }

    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    fn url(&self, path: &str) -> Url {
        self.api
            .join(path)
            .expect("API paths are valid relative URLs")
    }

    async fn check(resp: reqwest::Response) -> Result<reqwest::Response, ImmichError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().await.unwrap_or_default();
        let message = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| {
                v.get("message")
                    .map(|m| m.to_string().trim_matches('"').to_string())
            })
            .unwrap_or_else(|| body.chars().take(300).collect());
        Err(match status.as_u16() {
            401 => ImmichError::Unauthorized,
            403 => ImmichError::Forbidden(message),
            s => ImmichError::Status {
                status: s,
                body: message,
            },
        })
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T, ImmichError> {
        let resp = self.http.get(self.url(path)).send().await?;
        Ok(Self::check(resp).await?.json().await?)
    }

    async fn post_json<B: Serialize, T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ImmichError> {
        let resp = self.http.post(self.url(path)).json(body).send().await?;
        Ok(Self::check(resp).await?.json().await?)
    }

    pub async fn version(&self) -> Result<ServerVersion, ImmichError> {
        self.get_json("server/version").await
    }

    pub async fn me(&self) -> Result<User, ImmichError> {
        self.get_json("users/me").await
    }

    /// Albums the user owns or that are shared with them.
    pub async fn albums(&self) -> Result<Vec<Album>, ImmichError> {
        let mut albums: Vec<Album> = self.get_json("albums").await?;
        albums.sort_by_key(|a| a.album_name.to_lowercase());
        Ok(albums)
    }

    /// One page of assets, newest first.
    pub async fn search(&self, query: &AssetQuery, page: u32) -> Result<AssetPage, ImmichError> {
        const PAGE_SIZE: u32 = 60;
        let resp: SearchResponse = match query {
            AssetQuery::Recent => {
                self.post_json(
                    "search/metadata",
                    &MetadataSearch {
                        page,
                        size: PAGE_SIZE,
                        with_exif: true,
                        order: "desc",
                        album_ids: None,
                    },
                )
                .await?
            }
            AssetQuery::Album(id) => {
                self.post_json(
                    "search/metadata",
                    &MetadataSearch {
                        page,
                        size: PAGE_SIZE,
                        with_exif: true,
                        order: "desc",
                        album_ids: Some(vec![id.clone()]),
                    },
                )
                .await?
            }
            AssetQuery::Smart(text) => {
                self.post_json(
                    "search/smart",
                    &SmartSearch {
                        query: text,
                        page,
                        size: PAGE_SIZE,
                        with_exif: true,
                    },
                )
                .await?
            }
        };
        let next_page = resp
            .assets
            .next_page
            .as_deref()
            .and_then(|p| p.parse().ok());
        let items = resp
            .assets
            .items
            .into_iter()
            .filter(|a| a.is_pickable())
            .collect();
        Ok(AssetPage { items, next_page })
    }

    /// Small thumbnail bytes (WebP or JPEG, per server settings).
    pub async fn thumbnail(&self, asset_id: &str) -> Result<Vec<u8>, ImmichError> {
        let mut url = self.url(&format!("assets/{asset_id}/thumbnail"));
        url.query_pairs_mut().append_pair("size", "thumbnail");
        let resp = Self::check(self.http.get(url).send().await?).await?;
        Ok(resp.bytes().await?.to_vec())
    }

    /// Streams an asset's bytes to `dest`, returning the response's content type.
    pub async fn download_to(
        &self,
        asset_id: &str,
        rendition: Rendition,
        dest: &Path,
    ) -> Result<Option<String>, ImmichError> {
        let url = match rendition {
            Rendition::Original => self.url(&format!("assets/{asset_id}/original")),
            Rendition::FullSize => {
                let mut u = self.url(&format!("assets/{asset_id}/thumbnail"));
                u.query_pairs_mut().append_pair("size", "fullsize");
                u
            }
        };
        let resp = Self::check(self.http.get(url).send().await?).await?;
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_ascii_lowercase());

        let mut file = tokio::fs::File::create(dest).await?;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            file.write_all(&chunk?).await?;
        }
        // Through to the disk, as far as it allows (see `project::sync`).
        let file = file.into_std().await;
        tokio::task::spawn_blocking(move || crate::project::sync(&file))
            .await
            .map_err(std::io::Error::other)??;
        Ok(content_type)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendition {
    /// The file exactly as uploaded.
    Original,
    /// Immich's full-size JPEG/WebP conversion (needs the server setting on).
    FullSize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetQuery {
    Recent,
    Album(String),
    Smart(String),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MetadataSearch {
    page: u32,
    size: u32,
    with_exif: bool,
    order: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    album_ids: Option<Vec<String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SmartSearch<'a> {
    query: &'a str,
    page: u32,
    size: u32,
    with_exif: bool,
}

#[derive(Deserialize)]
struct SearchResponse {
    assets: SearchAssets,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchAssets {
    items: Vec<Asset>,
    #[serde(default)]
    next_page: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AssetPage {
    pub items: Vec<Asset>,
    pub next_page: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for ServerVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "v{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    #[serde(default)]
    pub name: Option<String>,
    pub email: String,
}

impl User {
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(&self.email)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Album {
    pub id: String,
    pub album_name: String,
    pub asset_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum AssetType {
    Image,
    Video,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: AssetType,
    pub original_file_name: String,
    #[serde(default)]
    pub original_mime_type: Option<String>,
    pub checksum: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub is_trashed: bool,
    #[serde(default)]
    pub exif_info: Option<Exif>,
    /// When the file was made (UTC): when it was taken, if it has no Exif date.
    #[serde(default)]
    pub file_created_at: Option<String>,
    /// The moment it was taken as the local clock read it, written as UTC.
    #[serde(default)]
    pub local_date_time: Option<String>,
}

impl Asset {
    /// Photos and videos the user can pick: not trashed, and not the hidden
    /// motion half of a Live Photo.
    fn is_pickable(&self) -> bool {
        matches!(self.kind, AssetType::Image | AssetType::Video)
            && !self.is_trashed
            && self.visibility.as_deref() != Some("hidden")
    }

    pub fn is_jpeg(&self) -> bool {
        match self.original_mime_type.as_deref() {
            Some(m) => m.eq_ignore_ascii_case("image/jpeg"),
            None => {
                let lower = self.original_file_name.to_ascii_lowercase();
                lower.ends_with(".jpg") || lower.ends_with(".jpeg")
            }
        }
    }

    /// Pixel dimensions of the original, from Exif if known, else the asset.
    pub fn original_dimensions(&self) -> Option<(u32, u32)> {
        let exif = self.exif_info.as_ref();
        let w = exif.and_then(|e| e.exif_image_width).or(self.width)?;
        let h = exif.and_then(|e| e.exif_image_height).or(self.height)?;
        Some((w, h))
    }
}

/// Original metadata Immich extracted. The fields beyond the dimensions are
/// for writing capture date, GPS and camera into converted JPEGs (to do).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct Exif {
    pub exif_image_width: Option<u32>,
    pub exif_image_height: Option<u32>,
    pub orientation: Option<String>,
    pub date_time_original: Option<String>,
    pub time_zone: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens_model: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{http_response, one_shot_server};

    #[test]
    fn normalizes_server_urls() {
        let ok = |i: &str| normalize_server_url(i).unwrap();
        assert_eq!(ok("photos.example.com"), "https://photos.example.com");
        assert_eq!(
            ok("https://photos.example.com/"),
            "https://photos.example.com"
        );
        assert_eq!(ok("http://10.0.0.5:2283/api"), "http://10.0.0.5:2283");
        assert_eq!(
            ok("https://example.com/immich/api/"),
            "https://example.com/immich"
        );
        assert!(normalize_server_url("ftp://x").is_err());
        assert!(normalize_server_url("").is_err());
    }

    #[test]
    fn parses_search_response_and_filters_unpickable() {
        let json = r#"{"assets":{"count":3,"total":3,"facets":[],"nextCursor":null,"nextPage":"2",
          "items":[
            {"id":"a","type":"IMAGE","originalFileName":"IMG_1.HEIC","originalMimeType":"image/heic",
             "checksum":"c1","width":4032,"height":3024,"visibility":"timeline","isTrashed":false,
             "exifInfo":{"exifImageWidth":4032,"exifImageHeight":3024,"make":"Apple"}},
            {"id":"v","type":"VIDEO","originalFileName":"IMG_1.MOV","checksum":"c2","visibility":"hidden","isTrashed":false},
            {"id":"t","type":"IMAGE","originalFileName":"x.jpg","checksum":"c3","visibility":"timeline","isTrashed":true},
            {"id":"o","type":"AUDIO","originalFileName":"x.mp3","checksum":"c4","isTrashed":false}
          ]}}"#;
        let resp: SearchResponse = serde_json::from_str(json).unwrap();
        let picked: Vec<_> = resp
            .assets
            .items
            .into_iter()
            .filter(Asset::is_pickable)
            .collect();
        assert_eq!(picked.len(), 1);
        let a = &picked[0];
        assert_eq!(a.kind, AssetType::Image);
        assert!(!a.is_jpeg());
        assert_eq!(a.original_dimensions(), Some((4032, 3024)));
    }

    #[tokio::test]
    async fn sends_api_key_and_parses_user() {
        let body = r#"{"id":"u1","name":"Jo","email":"jo@example.com"}"#;
        let (url, server) =
            one_shot_server(http_response("200 OK", "application/json", body.as_bytes())).await;
        let client = Client::new(&format!("{url}/api"), "secret-key").unwrap();
        let me = client.me().await.unwrap();
        assert_eq!(me.display_name(), "Jo");

        let request = server.await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /api/users/me "), "{request}");
        assert!(request.contains("x-api-key: secret-key"));
    }

    #[tokio::test]
    async fn maps_401_to_unauthorized() {
        let (url, _server) =
            one_shot_server(http_response("401 Unauthorized", "application/json", b"{}")).await;
        let client = Client::new(&url, "bad").unwrap();
        assert!(matches!(client.me().await, Err(ImmichError::Unauthorized)));
    }

    #[test]
    fn debug_output_hides_the_key() {
        let client = Client::new("https://example.com", "super-secret").unwrap();
        assert!(!format!("{client:?}").contains("super-secret"));
    }
}
