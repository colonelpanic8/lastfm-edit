//! Tag-enriched views of the mirror and reusable playlist definitions.
mod tags;
pub use tags::{sync_tags, Subject, TagEdit, TagStore, TagSync};

use crate::spotify::{Candidate, LikedSongs};
use crate::{FsStorage, Storage, TrackStats};
use rand::{seq::SliceRandom, SeedableRng};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use tags::Metadata;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Debug, PartialEq)]
pub struct Song {
    pub stats: TrackStats,
    /// Most frequently scrobbled release first.
    pub albums: Vec<String>,
    pub tags: BTreeMap<String, Evidence>,
    pub gap_verified: bool,
    pub liked: Vec<Candidate>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Evidence {
    pub source: String,
    pub strength: u32,
    pub personal: bool,
}

impl Song {
    pub fn subjects(&self) -> Vec<Subject> {
        let artist = &self.stats.artist;
        let mut items = vec![Subject::Artist(artist.clone())];
        items.extend(
            self.albums
                .iter()
                .map(|a| Subject::Album(artist.clone(), a.clone())),
        );
        items.push(Subject::Track(artist.clone(), self.stats.track.clone()));
        items
    }
}

pub struct Library {
    pub songs: Vec<Song>,
    pub edits: BTreeMap<Subject, TagEdit>,
    pub unlinked: BTreeSet<Subject>,
    pub as_of: u64,
    pub fetched: usize,
    pub settings: Settings,
    pub likes_synced_at: Option<u64>,
    pub liked_recordings: usize,
}

impl Library {
    pub async fn load(store: &FsStorage, settings: Settings) -> Result<Self> {
        Self::load_with_likes(store, settings, None).await
    }

    pub async fn load_with_likes(
        store: &FsStorage,
        settings: Settings,
        likes: Option<LikedSongs>,
    ) -> Result<Self> {
        let coverage = store.load_coverage().await?;
        let now = now();
        let as_of = coverage
            .last()
            .map_or(now, |s| now.min(s.end.saturating_sub(1)));
        let mut grouped = BTreeMap::new();
        for row in store.search_scrobbles("", 0, i64::MAX as usize).await? {
            let (stats, albums) = grouped
                .entry((row.artist.clone(), row.track.clone()))
                .or_insert_with(|| {
                    (
                        TrackStats {
                            artist: row.artist,
                            track: row.track,
                            count: 0,
                            first_uts: row.first_uts,
                            last_uts: row.latest_uts,
                        },
                        Vec::new(),
                    )
                });
            stats.count += row.count;
            stats.first_uts = stats.first_uts.min(row.first_uts);
            stats.last_uts = stats.last_uts.max(row.latest_uts);
            if let Some(album) = row.album.filter(|a| !a.trim().is_empty()) {
                albums.push((std::cmp::Reverse(row.count), album));
            }
        }
        let tags = TagStore::new(store.root());
        let edits = tags.edits()?;
        let metadata = tags.metadata()?;
        let mut unlinked = edits.keys().cloned().collect::<BTreeSet<_>>();
        let mut songs = grouped
            .into_values()
            .map(|(stats, mut albums)| {
                albums.sort();
                Song {
                    gap_verified: stats.last_uts <= as_of
                        && coverage.covers(stats.last_uts..as_of.saturating_add(1)),
                    stats,
                    albums: albums.into_iter().map(|(_, a)| a).collect(),
                    tags: BTreeMap::new(),
                    liked: Vec::new(),
                }
            })
            .collect();
        let likes_synced_at = likes.as_ref().map(|v| v.fetched_at);
        let liked_recordings = likes.as_ref().map_or(0, LikedSongs::recording_count);
        if let Some(likes) = likes {
            likes.attach(&mut songs);
        }
        for song in &mut songs {
            if !unlinked.is_empty() {
                for subject in song.subjects() {
                    unlinked.remove(&subject.normalized());
                }
            }
            resolve_tags(song, &metadata, &edits, &settings);
        }
        Ok(Self {
            songs,
            unlinked,
            as_of,
            edits,
            fetched: metadata.community.len(),
            settings,
            likes_synced_at,
            liked_recordings,
        })
    }

    pub fn tag_counts(&self) -> Vec<(String, usize)> {
        self.pool_tag_counts(TrackPool::PreferLiked)
    }

    pub fn pool_tag_counts(&self, pool: TrackPool) -> Vec<(String, usize)> {
        let mut counts = HashMap::new();
        for song in self.songs.iter().filter(|song| pool.includes(song)) {
            for tag in song.tags.keys() {
                *counts.entry(tag.clone()).or_insert(0usize) += 1;
            }
        }
        let mut tags: Vec<_> = counts.into_iter().collect();
        tags.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        tags
    }

    pub fn require_pool(&self, pool: TrackPool) -> Result<()> {
        if pool.needs_likes() && self.likes_synced_at.is_none() {
            return Err("Sync Spotify Liked Songs first in the app or with `scrobble-store spotify sync-likes`.".into());
        }
        Ok(())
    }

    pub fn generate(&self, rule: &Rule, seed: u64) -> Result<Vec<&Song>> {
        rule.validate()?;
        self.require_pool(rule.pool)?;
        let normalize = |list: &[String]| {
            list.iter()
                .map(|v| self.settings.canonical(v))
                .collect::<Vec<_>>()
        };
        let any = normalize(&rule.include_any);
        let all = normalize(&rule.include_all);
        let personal = normalize(&rule.include_personal);
        let exclude = normalize(&rule.exclude);
        let mut songs: Vec<_> = self
            .songs
            .iter()
            .filter(|song| {
                let stats = &song.stats;
                let gap = self.as_of.saturating_sub(stats.last_uts) / 86400;
                let matches = |tag: &String| {
                    song.tags
                        .get(tag)
                        .is_some_and(|e| e.personal || e.strength >= rule.min_strength)
                };
                rule.pool.includes(song)
                    && stats.count >= rule.min_plays
                    && (stats.count > 0
                        || (rule.first_played_days.is_none() && rule.last_played_days.is_none()))
                    && rule.max_plays.is_none_or(|n| stats.count <= n)
                    && (rule.min_gap_days == 0 || (song.gap_verified && gap >= rule.min_gap_days))
                    && (rule.ranking != Ranking::Rediscover || song.gap_verified)
                    && rule.first_played_days.is_none_or(|days| {
                        self.as_of.saturating_sub(stats.first_uts) / 86400 <= days
                    })
                    && rule.last_played_days.is_none_or(|days| gap <= days)
                    && all.iter().all(matches)
                    && !exclude.iter().any(matches)
                    && ((any.is_empty() && personal.is_empty())
                        || any.iter().any(matches)
                        || personal
                            .iter()
                            .any(|t| song.tags.get(t).is_some_and(|e| e.personal)))
            })
            .collect();
        use std::cmp::Reverse;
        match rule.ranking {
            Ranking::Plays => songs.sort_by_key(|s| Reverse(s.stats.count)),
            Ranking::Recent => songs.sort_by_key(|s| Reverse(s.stats.last_uts)),
            Ranking::Newest => songs.sort_by_key(|s| Reverse(s.stats.first_uts)),
            Ranking::DeepCuts => songs.sort_by_key(|s| s.stats.count),
            Ranking::Shuffle => songs.shuffle(&mut rand::rngs::StdRng::seed_from_u64(seed)),
            Ranking::Rediscover => {
                let score = |s: &Song| {
                    crate::insights::rediscover::score(
                        s.stats.count,
                        self.as_of - s.stats.last_uts,
                        rule.gap_weight,
                    )
                };
                songs.sort_by(|a, b| {
                    score(b)
                        .total_cmp(&score(a))
                        .then(b.stats.count.cmp(&a.stats.count))
                        .then(a.stats.last_uts.cmp(&b.stats.last_uts))
                });
            }
        }
        if rule.pool == TrackPool::PreferLiked {
            songs.sort_by_key(|s| s.liked.is_empty());
        }
        if let Some(cap) = rule.max_tracks_per_artist {
            let mut counts = HashMap::new();
            songs.retain(|s| {
                let n = counts.entry(s.stats.artist.to_lowercase()).or_insert(0);
                *n += 1;
                *n <= cap
            });
        }
        songs.truncate(rule.limit);
        Ok(songs)
    }

    pub fn expanded(&self) -> Result<Vec<Rule>> {
        let mut rules = self.settings.playlists.clone();
        let mut counts = HashMap::new();
        for group in &self.settings.groups {
            if !group.template.name.contains("{tag}") {
                return Err("Playlist group names must contain {tag}".into());
            }
            if group.template.pool.needs_likes() && self.likes_synced_at.is_none() {
                continue;
            }
            for (tag, _) in counts
                .entry(group.template.pool)
                .or_insert_with(|| self.pool_tag_counts(group.template.pool))
                .iter()
                .filter(|(tag, n)| {
                    *n >= group.min_tag_tracks
                        && !group
                            .ignore
                            .iter()
                            .any(|t| self.settings.canonical(t) == *tag)
                })
                .take(group.max_playlists)
            {
                let mut rule = group.template.clone();
                rule.name = rule.name.replace("{tag}", tag);
                rule.include_all.push(tag.clone());
                rules.push(rule);
            }
        }
        let mut names = BTreeSet::new();
        for rule in &rules {
            rule.validate()?;
            if !names.insert(clean(&rule.name)) {
                return Err(format!("Duplicate playlist name: {}", rule.name).into());
            }
        }
        Ok(rules)
    }
}

fn resolve_tags(
    song: &mut Song,
    data: &Metadata,
    edits: &BTreeMap<Subject, TagEdit>,
    settings: &Settings,
) {
    for subject in song.subjects() {
        let label = subject.kind();
        let key = subject.normalized();
        let edit = edits.get(&key);
        let hidden: BTreeSet<_> = edit
            .into_iter()
            .flat_map(|e| &e.hide)
            .map(|t| settings.canonical(t))
            .collect();
        song.tags.retain(|tag, _| !hidden.contains(tag));
        let mut add = |name: &str, strength, source: &str, personal| {
            let tag = settings.canonical(name);
            if tag.is_empty() || hidden.contains(&tag) {
                return;
            }
            if song
                .tags
                .get(&tag)
                .is_some_and(|e| (e.personal, e.strength) > (personal, strength))
            {
                return;
            }
            song.tags.insert(
                tag,
                Evidence {
                    source: format!("{source} · {label}"),
                    strength,
                    personal,
                },
            );
        };
        if let Some(values) = data.community.get(&key) {
            let weight = match subject {
                Subject::Artist(_) => settings.artist_weight,
                Subject::Album(..) => settings.album_weight,
                Subject::Track(..) => settings.track_weight,
            };
            for (tag, strength) in values {
                let score = strength.saturating_mul(weight) / 100;
                if weight > 0 && score >= settings.community_threshold {
                    add(tag, score, "Last.fm", false);
                }
            }
        }
        for tag in data.personal.get(&key).into_iter().flatten() {
            add(tag, 100, "Your Last.fm", true);
        }
        for tag in edit.into_iter().flat_map(|e| &e.add) {
            add(tag, 100, "Local", true);
        }
    }
}

pub fn clean(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
pub fn split_tags(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(clean)
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Ranking {
    #[default]
    Plays,
    Recent,
    Newest,
    DeepCuts,
    Shuffle,
    Rediscover,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum TrackPool {
    /// Only tracks in your Last.fm history.
    #[default]
    Scrobbles,
    /// Spotify Liked Songs, including songs with no scrobbles.
    LikedOnly,
    /// Spotify Liked Songs first, then the rest of your scrobbles.
    PreferLiked,
}

impl TrackPool {
    pub fn needs_likes(self) -> bool {
        self != Self::Scrobbles
    }

    pub fn includes(self, song: &Song) -> bool {
        match self {
            Self::Scrobbles => song.stats.count > 0,
            Self::LikedOnly => !song.liked.is_empty(),
            Self::PreferLiked => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    pub pool: TrackPool,
    pub ranking: Ranking,
    pub include_any: Vec<String>,
    pub include_all: Vec<String>,
    pub include_personal: Vec<String>,
    pub exclude: Vec<String>,
    pub min_strength: u32,
    pub min_plays: u64,
    pub max_plays: Option<u64>,
    pub min_gap_days: u64,
    pub gap_weight: u8,
    pub first_played_days: Option<u64>,
    pub last_played_days: Option<u64>,
    pub max_tracks_per_artist: Option<usize>,
    pub limit: usize,
}
impl Default for Rule {
    fn default() -> Self {
        Self {
            name: String::new(),
            pool: TrackPool::default(),
            ranking: Ranking::Plays,
            include_any: vec![],
            include_all: vec![],
            include_personal: vec![],
            exclude: vec![],
            min_strength: 0,
            min_plays: 0,
            max_plays: None,
            min_gap_days: 0,
            gap_weight: 50,
            first_played_days: None,
            last_played_days: None,
            max_tracks_per_artist: None,
            limit: 50,
        }
    }
}

impl Rule {
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() || self.name.chars().count() > 100 {
            return Err("Give the playlist a name of 1–100 characters".into());
        }
        if !(1..=100).contains(&self.limit)
            || self.max_tracks_per_artist == Some(0)
            || self.gap_weight > 100
            || self.max_plays.is_some_and(|n| n < self.min_plays)
        {
            return Err(
                "Check playlist size (1–100), play range, artist cap and gap weight (0–100)".into(),
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub min_tag_tracks: usize,
    pub max_playlists: usize,
    #[serde(default)]
    pub ignore: Vec<String>,
    pub template: Rule,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub aliases: BTreeMap<String, String>,
    pub community_threshold: u32,
    pub artist_weight: u32,
    pub album_weight: u32,
    pub track_weight: u32,
    pub playlists: Vec<Rule>,
    pub groups: Vec<Group>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            aliases: BTreeMap::new(),
            community_threshold: 10,
            artist_weight: 100,
            album_weight: 100,
            track_weight: 100,
            playlists: vec![],
            groups: vec![],
        }
    }
}
impl Settings {
    pub fn path(username: &str) -> Result<PathBuf> {
        if let Some(path) = std::env::var_os("SCROBBLE_PLAYLISTS_CONFIG") {
            return Ok(path.into());
        }
        if username.is_empty() || username.contains(['/', '\\']) || matches!(username, "." | "..") {
            return Err("Invalid Last.fm username".into());
        }
        Ok(dirs::config_dir()
            .ok_or("No configuration directory")?
            .join("scrobble-store")
            .join(username)
            .join("playlists.toml"))
    }

    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(toml::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save_rule(path: &Path, rule: &Rule, remove: bool) -> Result<()> {
        rule.validate()?;
        Self::update(path, |settings| {
            settings
                .playlists
                .retain(|r| clean(&r.name) != clean(&rule.name));
            if !remove {
                settings.playlists.push(rule.clone());
            }
        })
    }

    pub fn save_group(path: &Path, group: Group, remove: bool) -> Result<()> {
        group.template.validate()?;
        if !group.template.name.contains("{tag}")
            || group.min_tag_tracks == 0
            || group.max_playlists == 0
        {
            return Err("Use {tag} in the group name and positive group limits".into());
        }
        Self::update(path, |settings| {
            settings
                .groups
                .retain(|g| clean(&g.template.name) != clean(&group.template.name));
            if !remove {
                settings.groups.push(group);
            }
        })
    }

    fn update(path: &Path, change: impl FnOnce(&mut Self)) -> Result<()> {
        let _lock = crate::durable::try_lease(&path.with_extension("edit.lock"))?
            .ok_or("Playlist settings are busy")?;
        let mut settings = Self::load(path)?;
        change(&mut settings);
        crate::durable::atomic_write(path, toml::to_string_pretty(&settings)?.as_bytes())?;
        Ok(())
    }

    fn canonical(&self, name: &str) -> String {
        let key = clean(name);
        self.aliases
            .get(&key)
            .map(|alias| clean(alias))
            .unwrap_or(key)
    }
}

pub(crate) fn now() -> u64 {
    chrono::Utc::now().timestamp() as u64
}

#[cfg(test)]
#[path = "playlists_tests.rs"]
mod tests;
