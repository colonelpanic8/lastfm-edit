use super::{likes::LikedTrack, Result};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

const BASE: &str = "https://api.spotify.com/v1";

#[derive(Debug, thiserror::Error)]
#[error(
    "Open {url} and choose Make private in the playlist menu, then retry. No tracks were written."
)]
pub struct PrivacyRequired {
    pub url: String,
}

#[derive(Debug, thiserror::Error)]
#[error("Spotify denied access to Liked Songs. Reconnect Spotify to grant library read access, or run `scrobble-store spotify login`.")]
pub struct LibraryAccessRequired;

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
    #[serde(default)]
    is_local: bool,
}

#[derive(Deserialize)]
struct SavedTrack {
    track: Option<Track>,
}

#[derive(Deserialize)]
struct SavedPage {
    offset: usize,
    total: usize,
    next: Option<String>,
    items: Vec<Option<SavedTrack>>,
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

    async fn library_request(&self, request: RequestBuilder) -> Result<Response> {
        let response = request
            .bearer_auth(self.access)
            .send()
            .await
            .map_err(|error| error.without_url())?;
        if response.status() == StatusCode::FORBIDDEN {
            return Err(LibraryAccessRequired.into());
        }
        check_status(response, "read Liked Songs")
    }

    pub(super) async fn liked_tracks(
        &self,
        mut progress: impl FnMut(usize, usize) -> bool,
    ) -> Result<Vec<LikedTrack>> {
        let mut tracks = Vec::new();
        let mut seen = HashSet::new();
        let mut offset = 0;
        let mut total = None;
        loop {
            let page = self
                .library_request(
                    self.client
                        .get(format!("{}/me/tracks", self.base))
                        .query(&[("limit", 50), ("offset", offset)]),
                )
                .await?
                .json::<SavedPage>()
                .await?;
            let end = offset + page.items.len();
            if page.offset != offset
                || total.is_some_and(|n| n != page.total)
                || end > page.total
                || (page.next.is_some() != (end < page.total))
                || (end == offset && end < page.total)
            {
                return Err(
                    "Spotify returned incomplete or changing Liked Songs. Sync again.".into(),
                );
            }
            total = Some(page.total);
            for track in page.items.into_iter().flatten().filter_map(|s| s.track) {
                if !track.usable() || !seen.insert(track.uri.clone()) {
                    continue;
                }
                let credits = track.credits();
                tracks.push(LikedTrack {
                    recording: track.into_candidate(&credits, true),
                    credits,
                });
            }
            if !progress(end, page.total) {
                return Err("Stopped before replacing the Liked Songs cache.".into());
            }
            if page.next.is_none() {
                return Ok(tracks);
            }
            offset = end;
        }
    }

    pub(super) async fn require_liked(&self, uris: &[String]) -> Result<()> {
        for batch in uris.chunks(40) {
            let saved = self
                .library_request(
                    self.client
                        .get(format!("{}/me/library/contains", self.base))
                        .query(&[("uris", batch.join(","))]),
                )
                .await?
                .json::<Vec<bool>>()
                .await?;
            if saved.len() != batch.len() || saved.contains(&false) {
                return Err("The selection no longer matches your Liked Songs. Sync Liked Songs and preview again. The playlist was left intact.".into());
            }
        }
        Ok(())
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

pub(super) fn normalize(value: &str) -> String {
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

impl Track {
    fn usable(&self) -> bool {
        !self.is_local
            && self.is_playable != Some(false)
            && valid_uri(&self.uri)
            && !self.name.trim().is_empty()
            && self
                .artists
                .first()
                .is_some_and(|a| !a.name.trim().is_empty())
    }

    fn credits(&self) -> Vec<String> {
        self.artists.iter().map(|a| a.name.clone()).collect()
    }

    fn into_candidate(self, credits: &[String], exact: bool) -> Candidate {
        Candidate {
            explicit: self.explicit,
            uri: self.uri,
            title: self.name,
            artist: credits.join(", "),
            album: self.album.map(|a| a.name).unwrap_or_default(),
            isrc: self
                .external_ids
                .and_then(|e| e.isrc)
                .filter(|s| !s.is_empty()),
            exact,
        }
    }
}

pub(super) fn artist_keys(credits: &[String]) -> [String; 3] {
    [
        normalize(&credits[0]),
        normalize(&credits.join(", ")),
        normalize(&credits.join(" and ")),
    ]
}

fn candidates(artist: &str, title: &str, tracks: Vec<Track>) -> Vec<Candidate> {
    let artist = normalize(artist);
    let title = normalize(title);
    tracks
        .into_iter()
        .filter(Track::usable)
        .map(|t| {
            let credits = t.credits();
            let exact = !artist.is_empty()
                && !title.is_empty()
                && normalize(&t.name) == title
                && artist_keys(&credits).contains(&artist);
            t.into_candidate(&credits, exact)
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
