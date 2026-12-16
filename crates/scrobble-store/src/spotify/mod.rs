mod api;
mod auth;
mod likes;

use self::api::{http_client, Spotify};
use crate::durable;
use crate::insights::rediscover::Options;
use crate::playlists::{clean, now, Ranking, Result, Rule, Song, TrackPool};
pub use api::{Candidate, LibraryAccessRequired, PrivacyRequired};
pub use likes::LikedSongs;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    client_id: String,
    lastfm_username: Option<String>,
    playlist_name: String,
    pool: TrackPool,
    redirect_port: u16,
    limit: usize,
    min_plays: u64,
    min_gap_days: u64,
    gap_weight: u8,
}

impl Default for Config {
    fn default() -> Self {
        let rank = Options::default();
        Self {
            client_id: String::new(),
            lastfm_username: None,
            playlist_name: "Forgotten Favorites".into(),
            pool: TrackPool::Scrobbles,
            redirect_port: auth::DEFAULT_PORT,
            limit: 50,
            min_plays: rank.min_plays,
            min_gap_days: rank.min_gap_days,
            gap_weight: rank.gap_weight,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct State {
    client_id: String,
    account: String,
    encrypted_refresh_token: String,
    marker: Uuid,
    playlist_id: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct Cache {
    account: String,
    tracks: BTreeMap<String, Search>,
}

#[derive(Deserialize, Serialize)]
struct Search {
    expires: u64,
    candidates: Vec<Candidate>,
}

#[derive(Serialize, Deserialize)]
struct Managed {
    marker: Uuid,
    id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Review {
    pub artist: String,
    pub title: String,
    pub albums: Vec<String>,
    pub candidates: Vec<Candidate>,
    pub choice: Choice,
    pub liked_only: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub enum Choice {
    #[default]
    Auto,
    Skip,
    Pin(String),
}

impl Review {
    pub fn allows_pin(&self, uri: &str) -> bool {
        !self.liked_only || self.candidates.iter().any(|c| c.uri == uri)
    }

    pub fn uri(&self) -> Option<&str> {
        match &self.choice {
            Choice::Auto => api::best(&self.candidates, &self.albums).map(|t| t.uri.as_str()),
            Choice::Skip => None,
            Choice::Pin(uri) => self.allows_pin(uri).then_some(uri),
        }
    }

    pub fn status(&self) -> &'static str {
        match &self.choice {
            Choice::Pin(uri) if !self.allows_pin(uri) => "Pinned recording is outside Liked Songs",
            Choice::Pin(_) => "Pinned",
            Choice::Skip => "Skipped",
            Choice::Auto if self.uri().is_some() => "Matched",
            Choice::Auto if self.candidates.iter().any(|t| t.exact) => "Ambiguous",
            Choice::Auto => "No exact match",
        }
    }
}

pub fn uris(rows: &[Review], limit: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    rows.iter()
        .filter_map(Review::uri)
        .filter(|s| seen.insert(*s))
        .take(limit)
        .map(str::to_owned)
        .collect()
}

#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct Paths {
    #[cfg_attr(
        feature = "cli",
        arg(long, global = true, env = "SCROBBLE_SPOTIFY_CONFIG")
    )]
    pub config: Option<PathBuf>,
    #[cfg_attr(
        feature = "cli",
        arg(long, global = true, env = "SCROBBLE_SPOTIFY_STATE_DIR")
    )]
    pub state_dir: Option<PathBuf>,
    #[cfg_attr(
        feature = "cli",
        arg(long, global = true, env = "SCROBBLE_SPOTIFY_CACHE_DIR")
    )]
    pub cache_dir: Option<PathBuf>,
}

pub struct Connection {
    config: Config,
    state_dir: PathBuf,
    cache_dir: PathBuf,
    client: reqwest::Client,
    _lease: fs::File,
}

impl Paths {
    fn state_dir(&self) -> Result<PathBuf> {
        location(
            &self.state_dir,
            "SCROBBLE_SPOTIFY_STATE_DIR",
            dirs::state_dir,
            "spotify",
        )
    }

    fn cache_dir(&self) -> Result<PathBuf> {
        location(
            &self.cache_dir,
            "SCROBBLE_SPOTIFY_CACHE_DIR",
            dirs::cache_dir,
            "spotify",
        )
    }
}

impl Connection {
    pub fn open(paths: Paths) -> Result<Self> {
        let config_path = location(
            &paths.config,
            "SCROBBLE_SPOTIFY_CONFIG",
            dirs::config_dir,
            "spotify.toml",
        )?;
        let text = fs::read_to_string(&config_path)
            .map_err(|e| format!("Read Spotify config {}: {e}", config_path.display()))?;
        let config: Config = toml::from_str(&text)?;
        if config.client_id.is_empty() {
            return Err("Set client_id in spotify.toml".into());
        }
        let state_dir = paths.state_dir()?;
        let cache_dir = paths.cache_dir()?;
        let lease = durable::try_lease(&state_dir.join("sync.lock"))?
            .ok_or("Another Spotify command is running")?;
        Ok(Self {
            config,
            state_dir,
            cache_dir,
            client: http_client()?,
            _lease: lease,
        })
    }

    pub fn username(&self) -> Option<&str> {
        self.config.lastfm_username.as_deref()
    }

    pub fn legacy_rule(&self) -> Rule {
        Rule {
            name: self.config.playlist_name.clone(),
            pool: self.config.pool,
            ranking: Ranking::Rediscover,
            min_plays: self.config.min_plays,
            min_gap_days: self.config.min_gap_days,
            gap_weight: self.config.gap_weight,
            limit: self.config.limit,
            ..Default::default()
        }
    }

    pub async fn login(&self, show: impl FnOnce(String)) -> Result<()> {
        let path = self.state_dir.join("session.json");
        let tokens = auth::authorize(
            &self.client,
            &self.config.client_id,
            self.config.redirect_port,
            show,
        )
        .await?;
        let account = Spotify::new(&self.client, &tokens.access_token)
            .account()
            .await?;
        let mut state = match read_json::<State>(&path)? {
            Some(state) if state.account == account => state,
            Some(_) => {
                return Err(
                    "A different Spotify account is connected. Use a separate state directory."
                        .into(),
                )
            }
            None => State {
                client_id: String::new(),
                account,
                encrypted_refresh_token: String::new(),
                marker: Uuid::new_v4(),
                playlist_id: None,
            },
        };
        state.client_id.clone_from(&self.config.client_id);
        state.encrypted_refresh_token = credential(
            "encrypt",
            &tokens
                .refresh_token
                .ok_or("Missing Spotify refresh token")?,
        )?;
        write_private_json(&path, &state)
    }

    pub async fn session(&self) -> Result<Session<'_>> {
        let path = self.state_dir.join("session.json");
        let mut state: State = read_json(&path)?.ok_or("Connect Spotify first")?;
        if state.client_id != self.config.client_id {
            return Err("The Spotify Client ID changed. Reconnect Spotify.".into());
        }
        let token = credential("decrypt", &state.encrypted_refresh_token)?;
        let tokens = auth::refresh(&self.client, &state.client_id, &token).await?;
        if let Some(refresh) = tokens.refresh_token {
            state.encrypted_refresh_token = credential("encrypt", &refresh)?;
            write_private_json(&path, &state)?;
        }
        Ok(Session {
            connection: self,
            state,
            access: tokens.access_token,
        })
    }

    pub fn review_likes(&self, songs: &[&Song]) -> Result<Vec<Review>> {
        self.review_rows(songs, TrackPool::LikedOnly)
    }

    fn review_rows(&self, songs: &[&Song], pool: TrackPool) -> Result<Vec<Review>> {
        let choices: BTreeMap<String, Choice> =
            read_json(&self.state_dir.join("choices.json"))?.unwrap_or_default();
        songs
            .iter()
            .map(|song| {
                let artist = &song.stats.artist;
                let title = &song.stats.track;
                let key = serde_json::to_string(&(artist, title))?;
                Ok(Review {
                    artist: artist.clone(),
                    title: title.clone(),
                    albums: song.albums.clone(),
                    candidates: if pool.needs_likes() {
                        song.liked.clone()
                    } else {
                        vec![]
                    },
                    choice: choices.get(&key).cloned().unwrap_or_default(),
                    liked_only: pool == TrackPool::LikedOnly,
                })
            })
            .collect()
    }

    pub fn save_choices(&self, rows: &[Review]) -> Result<()> {
        let path = self.state_dir.join("choices.json");
        let mut choices: BTreeMap<String, Choice> = read_json(&path)?.unwrap_or_default();
        for row in rows {
            let key = serde_json::to_string(&(&row.artist, &row.title))?;
            match &row.choice {
                Choice::Auto => {
                    choices.remove(&key);
                }
                Choice::Pin(uri) if !api::valid_uri(uri) => {
                    return Err("Invalid Spotify track URI".into())
                }
                choice => {
                    choices.insert(key, choice.clone());
                }
            }
        }
        write_private_json(&path, &choices)
    }
}

pub struct Session<'a> {
    connection: &'a Connection,
    state: State,
    access: String,
}

impl Session<'_> {
    pub async fn review(&self, songs: &[&Song], limit: usize) -> Result<Vec<Review>> {
        self.review_pool(songs, limit, TrackPool::Scrobbles).await
    }

    pub async fn review_pool(
        &self,
        songs: &[&Song],
        limit: usize,
        pool: TrackPool,
    ) -> Result<Vec<Review>> {
        let spotify = Spotify::new(&self.connection.client, &self.access);
        let path = self.connection.cache_dir.join("candidates-v2.json");
        let mut cache: Cache = if pool == TrackPool::LikedOnly {
            Cache::default()
        } else {
            read_json(&path)?.unwrap_or_default()
        };
        if cache.account != self.state.account {
            cache = Cache {
                account: self.state.account.clone(),
                ..Default::default()
            };
        }
        cache.tracks.retain(|_, v| v.expires > now());
        let mut rows = Vec::new();
        for mut row in self.connection.review_rows(songs, pool)? {
            if !row.liked_only && row.candidates.is_empty() {
                let key = serde_json::to_string(&(&row.artist, &row.title))?;
                row.candidates = match cache.tracks.get(&key) {
                    Some(entry) => entry.candidates.clone(),
                    None if row.choice != Choice::Auto => vec![],
                    None => {
                        let candidates = spotify.search(&row.artist, &row.title).await?;
                        let ttl = if candidates.is_empty() {
                            86400
                        } else {
                            7 * 86400
                        };
                        cache.tracks.insert(
                            key,
                            Search {
                                expires: now() + ttl,
                                candidates: candidates.clone(),
                            },
                        );
                        write_private_json(&path, &cache)?;
                        candidates
                    }
                };
            }
            rows.push(row);
            if uris(&rows, limit).len() == limit {
                break;
            }
        }
        Ok(rows)
    }

    pub async fn publish(&mut self, name: &str, legacy: bool, tracks: &[String]) -> Result<String> {
        self.publish_pool(name, legacy, tracks, TrackPool::Scrobbles)
            .await
    }

    pub async fn publish_pool(
        &mut self,
        name: &str,
        legacy: bool,
        tracks: &[String],
        pool: TrackPool,
    ) -> Result<String> {
        let spotify = Spotify::new(&self.connection.client, &self.access);
        self.connection
            .publish_to(&spotify, &mut self.state, name, legacy, tracks, pool)
            .await
    }
}

impl Connection {
    async fn publish_to(
        &self,
        spotify: &Spotify<'_>,
        state: &mut State,
        name: &str,
        legacy: bool,
        tracks: &[String],
        pool: TrackPool,
    ) -> Result<String> {
        if tracks.is_empty() || tracks.len() > 100 || tracks.iter().any(|s| !api::valid_uri(s)) {
            return Err("No valid track list (1–100). Playlist left intact.".into());
        }
        let path = self.state_dir.join("playlists.json");
        let mut entries: BTreeMap<String, Managed> = read_json(&path)?.unwrap_or_default();
        let key = clean(name);
        let (marker, id) = if legacy {
            (state.marker, state.playlist_id.clone())
        } else {
            if key.is_empty() || key == clean(&self.config.playlist_name) {
                return Err("Choose a distinct name for this playlist. The original Rediscover name is reserved.".into());
            }
            let entry = entries.entry(key.clone()).or_insert_with(|| Managed {
                marker: Uuid::new_v4(),
                id: None,
            });
            (entry.marker, entry.id.clone())
        };
        if pool == TrackPool::LikedOnly {
            spotify.require_liked(tracks).await?;
        }
        let id = match id {
            Some(id) => id,
            None => {
                if !legacy {
                    write_private_json(&path, &entries)?;
                }
                let description = format!("Refreshed from Last.fm by Scrobble Scrubber ({marker})");
                let id = spotify.playlist(name.trim(), &description).await?;
                if legacy {
                    state.playlist_id = Some(id.clone());
                    write_private_json(&self.state_dir.join("session.json"), state)?;
                } else {
                    entries.get_mut(&key).unwrap().id = Some(id.clone());
                    write_private_json(&path, &entries)?;
                }
                id
            }
        };
        spotify.replace_tracks(&id, tracks).await?;
        Ok(format!("https://open.spotify.com/playlist/{id}"))
    }
}

fn location(
    override_path: &Option<PathBuf>,
    variable: &str,
    directory: fn() -> Option<PathBuf>,
    name: &str,
) -> Result<PathBuf> {
    override_path
        .clone()
        .or_else(|| std::env::var_os(variable).map(PathBuf::from))
        .or_else(|| directory().map(|dir| dir.join("scrobble-store").join(name)))
        .ok_or_else(|| format!("Cannot determine the Spotify {name} location").into())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn write_private_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path
        .parent()
        .ok_or("Expected a file with a parent directory")?;
    durable::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temp, value)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn credential(operation: &str, value: &str) -> Result<String> {
    let mut child = Process::new("systemd-creds")
        .args([
            operation,
            "--user",
            "--name=spotify-refresh-token",
            "-",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Spotify token storage requires systemd-creds: {error}"))?;
    let write = child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(value.as_bytes());
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(
            format!("systemd-creds could not {operation} the Spotify token for this user").into(),
        );
    }
    write?;
    Ok(String::from_utf8(output.stdout)?)
}

#[cfg(test)]
#[path = "spotify_tests.rs"]
mod tests;
