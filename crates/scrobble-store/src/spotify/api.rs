use super::Result;
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use unicode_normalization::UnicodeNormalization;

const BASE: &str = "https://api.spotify.com/v1";

#[derive(Debug, thiserror::Error)]
#[error(
    "Open {url} and choose Make private in the playlist menu, then retry. No tracks were written."
)]
pub struct PrivacyRequired {
    pub url: String,
}

pub(super) fn http_client() -> Result<Client> {
    Ok(Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(25))
        .build()?)
}

pub(super) async fn send(request: RequestBuilder, action: &str) -> Result<Response> {
    let response = request
        .send()
        .await
        .map_err(|error| format!("Spotify {action}: {}", error.without_url()))?;
    check_status(response, action)
}

pub(super) fn check_status(response: Response, action: &str) -> Result<Response> {
    match response.status() {
        status if status.is_success() => Ok(response),
        StatusCode::TOO_MANY_REQUESTS => {
            let retry = response
                .headers()
                .get("Retry-After")
                .and_then(|v| v.to_str().ok());
            Err(match retry {
                Some(seconds) => format!("Spotify {action} hit a limit. Retry after {seconds}s."),
                None => format!("Spotify {action} hit a rate or quota limit. Retry later."),
            }
            .into())
        }
        status => Err(format!("Spotify {action} returned HTTP {status}").into()),
    }
}

pub(super) struct Spotify<'a> {
    client: &'a Client,
    access: &'a str,
    base: &'a str,
}

#[derive(Deserialize)]
struct Profile {
    account_id: Option<String>,
    id: Option<String>,
}

#[derive(Deserialize)]
struct Search {
    tracks: Page<Track>,
}

#[derive(Deserialize)]
struct Page<T> {
    items: Vec<T>,
    next: Option<String>,
}

#[derive(Deserialize)]
struct Track {
    uri: String,
    name: String,
    artists: Vec<Artist>,
    is_playable: Option<bool>,
    album: Option<Album>,
    external_ids: Option<ExternalIds>,
    explicit: Option<bool>,
}

#[derive(Deserialize)]
struct Album {
    name: String,
}
#[derive(Deserialize)]
struct ExternalIds {
    isrc: Option<String>,
}

#[derive(Deserialize)]
struct Artist {
    name: String,
}

#[derive(Deserialize)]
struct Playlist {
    id: String,
    description: Option<String>,
    public: Option<bool>,
}

impl<'a> Spotify<'a> {
    pub fn new(client: &'a Client, access: &'a str) -> Self {
        Self {
            client,
            access,
            base: BASE,
        }
    }

    pub async fn account(&self) -> Result<String> {
        let response = send(
            self.client
                .get(format!("{}/me", self.base))
                .bearer_auth(self.access),
            "profile",
        )
        .await?;
        let profile = response.json::<Profile>().await?;
        profile
            .account_id
            .or(profile.id)
            .ok_or_else(|| "Missing Spotify account ID".into())
    }

    pub async fn search(&self, artist: &str, title: &str) -> Result<Vec<Candidate>> {
        let query = format!(
            "track:{} artist:{}",
            title.replace('"', ""),
            artist.replace('"', "")
        );
        let response = send(
            self.client
                .get(format!("{}/search", self.base))
                .bearer_auth(self.access)
                .query(&[("q", query.as_str()), ("type", "track"), ("limit", "10")]),
            "track search",
        )
        .await?;
        let search = response.json::<Search>().await?;
        Ok(candidates(artist, title, search.tracks.items))
    }

    pub async fn playlist(&self, name: &str, description: &str) -> Result<String> {
        // Recover a playlist created before an interrupted run could save its ID.
        let mut offset = 0;
        loop {
            let response = send(
                self.client
                    .get(format!("{}/me/playlists", self.base))
                    .bearer_auth(self.access)
                    .query(&[("limit", 50), ("offset", offset)]),
                "list playlists",
            )
            .await?;
            let page = response.json::<Page<Playlist>>().await?;
            if let Some(playlist) = page
                .items
                .iter()
                .find(|playlist| playlist.description.as_deref() == Some(description))
            {
                return Ok(playlist.id.clone());
            }
            if page.next.is_none() || page.items.is_empty() {
                break;
            }
            offset += page.items.len();
        }
        let response = send(
            self.client
                .post(format!("{}/me/playlists", self.base))
                .bearer_auth(self.access)
                .json(&json!({"name": name, "description": description, "public": false})),
            "create playlist",
        )
        .await?;
        Ok(response.json::<Playlist>().await?.id)
    }

    pub async fn replace_tracks(&self, playlist: &str, tracks: &[String]) -> Result<()> {
        if playlist.is_empty() || !playlist.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("Invalid Spotify playlist ID".into());
        }
        let url = format!("{}/playlists/{playlist}", self.base);
        let visibility = send(
            self.client
                .get(&url)
                .bearer_auth(self.access)
                .query(&[("fields", "id,public")]),
            "check playlist visibility",
        )
        .await?
        .json::<Playlist>()
        .await?;
        if visibility.id != playlist {
            return Err("Spotify returned a different playlist. No tracks were written.".into());
        }
        if visibility.public != Some(false) {
            return Err(PrivacyRequired {
                url: format!("https://open.spotify.com/playlist/{playlist}"),
            }
            .into());
        }
        send(
            self.client
                .put(format!("{url}/items"))
                .bearer_auth(self.access)
                .json(&json!({"uris": tracks})),
            "refresh playlist",
        )
        .await?;
        Ok(())
    }
}

fn normalize(value: &str) -> String {
    value
        .nfkc()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub isrc: Option<String>,
    pub explicit: Option<bool>,
    pub exact: bool,
}

pub(super) fn valid_uri(uri: &str) -> bool {
    uri.strip_prefix("spotify:track:")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn candidates(artist: &str, title: &str, tracks: Vec<Track>) -> Vec<Candidate> {
    let artist = normalize(artist);
    let title = normalize(title);
    tracks
        .into_iter()
        .filter(|t| t.is_playable != Some(false) && valid_uri(&t.uri))
        .map(|t| {
            let credits = t
                .artists
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>();
            let credited = credits.join(", ");
            let exact = !artist.is_empty()
                && !title.is_empty()
                && normalize(&t.name) == title
                && (t
                    .artists
                    .first()
                    .is_some_and(|a| normalize(&a.name) == artist)
                    || normalize(&credited) == artist
                    || normalize(&credits.join(" and ")) == artist);
            Candidate {
                explicit: t.explicit,
                uri: t.uri,
                title: t.name,
                artist: credited,
                album: t.album.map(|a| a.name).unwrap_or_default(),
                isrc: t
                    .external_ids
                    .and_then(|e| e.isrc)
                    .filter(|s| !s.is_empty()),
                exact,
            }
        })
        .collect()
}

pub(super) fn best<'a>(tracks: &'a [Candidate], albums: &[String]) -> Option<&'a Candidate> {
    let exact = tracks.iter().filter(|t| t.exact);
    let album_matches = |t: &&Candidate| {
        !t.album.is_empty() && albums.iter().any(|a| normalize(a) == normalize(&t.album))
    };
    let has_album = exact.clone().any(|t| album_matches(&t));
    let mut pool = exact.filter(|t| !has_album || album_matches(t));
    let first = pool.next()?;
    pool.all(|t| t.uri == first.uri || (first.isrc.is_some() && first.isrc == t.isrc))
        .then_some(first)
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod tests;
