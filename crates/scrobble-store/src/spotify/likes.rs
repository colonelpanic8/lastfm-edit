use super::{
    api::{artist_keys, normalize, valid_uri},
    now, read_json, write_private_json, Candidate, Choice, Paths, Result, Session, Spotify, State,
};
use crate::{playlists::Song, TrackStats};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

const FILE: &str = "liked-songs-v1.json";

#[derive(Serialize, Deserialize)]
pub(super) struct LikedTrack {
    pub recording: Candidate,
    pub credits: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct LikedSongs {
    account: String,
    pub fetched_at: u64,
    tracks: Vec<LikedTrack>,
    #[serde(skip)]
    pins: HashMap<String, (String, String)>,
}

impl Paths {
    pub fn cached_likes(&self) -> Result<Option<LikedSongs>> {
        let path = self.cache_dir()?.join(FILE);
        let Some(mut likes) = read_json::<LikedSongs>(&path)? else {
            return Ok(None);
        };
        let state_dir = self.state_dir()?;
        let Some(state) = read_json::<State>(&state_dir.join("session.json"))? else {
            return Ok(None);
        };
        if state.account != likes.account {
            return Ok(None);
        }
        if likes
            .tracks
            .iter()
            .any(|t| t.credits.is_empty() || !valid_uri(&t.recording.uri))
        {
            return Err("Invalid Liked Songs cache. Sync Liked Songs again.".into());
        }
        likes.load_pins(&state_dir)?;
        Ok(Some(likes))
    }
}

impl Session<'_> {
    pub async fn sync_likes(
        &self,
        progress: impl FnMut(usize, usize) -> bool,
    ) -> Result<LikedSongs> {
        let spotify = Spotify::new(&self.connection.client, &self.access);
        self.sync_likes_from(&spotify, progress).await
    }

    pub(super) async fn sync_likes_from(
        &self,
        spotify: &Spotify<'_>,
        progress: impl FnMut(usize, usize) -> bool,
    ) -> Result<LikedSongs> {
        let tracks = spotify.liked_tracks(progress).await?;
        let mut likes = LikedSongs {
            account: self.state.account.clone(),
            fetched_at: now(),
            tracks,
            pins: HashMap::new(),
        };
        likes.load_pins(&self.connection.state_dir)?;
        write_private_json(&self.connection.cache_dir.join(FILE), &likes)?;
        Ok(likes)
    }
}

impl LikedSongs {
    pub fn recording_count(&self) -> usize {
        self.tracks.len()
    }

    fn load_pins(&mut self, state_dir: &Path) -> Result<()> {
        let choices: BTreeMap<String, Choice> =
            read_json(&state_dir.join("choices.json"))?.unwrap_or_default();
        for (key, choice) in choices {
            if let Choice::Pin(uri) = choice {
                self.pins.insert(uri, serde_json::from_str(&key)?);
            }
        }
        Ok(())
    }

    pub(crate) fn attach(self, songs: &mut Vec<Song>) {
        let mut index = HashMap::<(String, String), Vec<usize>>::new();
        let mut pinned = HashMap::new();
        for (i, song) in songs.iter().enumerate() {
            let stats = &song.stats;
            index
                .entry((normalize(&stats.artist), normalize(&stats.track)))
                .or_default()
                .push(i);
            if !self.pins.is_empty() {
                pinned.insert((stats.artist.clone(), stats.track.clone()), i);
            }
        }
        for LikedTrack { recording, credits } in self.tracks {
            let title = normalize(&recording.title);
            let keys = artist_keys(&credits);
            let pin = self
                .pins
                .get(&recording.uri)
                .and_then(|key| pinned.get(key))
                .copied();
            let matched = pin.or_else(|| {
                keys.iter()
                    .filter(|artist| !artist.is_empty() && !title.is_empty())
                    .filter_map(|artist| index.get(&(artist.clone(), title.clone())))
                    .flatten()
                    .copied()
                    .max_by_key(|&i| {
                        let song = &songs[i];
                        let same_album = !recording.album.is_empty()
                            && song
                                .albums
                                .iter()
                                .any(|album| normalize(album) == normalize(&recording.album));
                        (same_album, song.stats.count)
                    })
            });
            let i = matched.unwrap_or_else(|| {
                let i = songs.len();
                index.entry((keys[0].clone(), title)).or_default().push(i);
                songs.push(Song {
                    stats: TrackStats {
                        artist: credits[0].clone(),
                        track: recording.title.clone(),
                        count: 0,
                        first_uts: 0,
                        last_uts: 0,
                    },
                    albums: Vec::new(),
                    tags: BTreeMap::new(),
                    gap_verified: false,
                    liked: Vec::new(),
                });
                i
            });
            let song = &mut songs[i];
            if song.stats.count == 0
                && !recording.album.is_empty()
                && !song.albums.contains(&recording.album)
            {
                song.albums.push(recording.album.clone());
            }
            song.liked.push(recording);
        }
    }
}
