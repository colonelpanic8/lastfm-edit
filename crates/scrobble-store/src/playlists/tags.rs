use super::{clean, now, Library, Result, TrackPool};
use crate::durable;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Artist(String),
    Album(String, String),
    Track(String, String),
}

impl Subject {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Artist(_) => "artist",
            Self::Album(..) => "album",
            Self::Track(..) => "track",
        }
    }
    pub fn name(&self) -> &str {
        match self {
            Self::Artist(a) | Self::Album(_, a) | Self::Track(_, a) => a,
        }
    }
    pub fn normalized(&self) -> Self {
        match self {
            Self::Artist(a) => Self::Artist(clean(a)),
            Self::Album(a, b) => Self::Album(clean(a), clean(b)),
            Self::Track(a, t) => Self::Track(clean(a), clean(t)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TagEdit {
    pub add: Vec<String>,
    pub hide: Vec<String>,
}

pub struct TagStore {
    root: PathBuf,
}

type Tags = BTreeMap<String, u32>;
type Personal = BTreeMap<Subject, Vec<String>>;

#[derive(Default)]
pub(super) struct Metadata {
    pub community: BTreeMap<Subject, Tags>,
    pub personal: Personal,
}

impl TagStore {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
        }
    }

    fn cache(&self) -> Result<Connection> {
        let db = Connection::open(self.root.join("index/tags.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS community (
            subject TEXT PRIMARY KEY, tags TEXT NOT NULL, fetched INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS personal (
            id INTEGER PRIMARY KEY, assignments TEXT NOT NULL, fetched INTEGER NOT NULL
        );",
        )?;
        Ok(db)
    }

    pub fn edits(&self) -> Result<BTreeMap<Subject, TagEdit>> {
        let path = self.root.join("tags/local.json");
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice::<Vec<(Subject, TagEdit)>>(&bytes)?
                .into_iter()
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn update(&self, subjects: &[Subject], edit: TagEdit, append: bool) -> Result<()> {
        let _lock = durable::try_lease(&self.root.join("index/tag-edit.lock"))?
            .ok_or("Tags are being edited")?;
        let mut edits = self.edits()?;
        for subject in subjects {
            let key = subject.normalized();
            let item = edits.entry(key.clone()).or_default();
            if !append {
                *item = TagEdit::default();
            }
            for (values, add) in [(&edit.add, true), (&edit.hide, false)] {
                for value in values {
                    let tag = clean(value);
                    item.add.retain(|v| v != &tag);
                    item.hide.retain(|v| v != &tag);
                    if !tag.is_empty() {
                        if add {
                            item.add.push(tag)
                        } else {
                            item.hide.push(tag)
                        }
                    }
                }
            }
            if item == &TagEdit::default() {
                edits.remove(&key);
            }
        }
        durable::atomic_write(
            &self.root.join("tags/local.json"),
            &serde_json::to_vec_pretty(&edits.into_iter().collect::<Vec<_>>())?,
        )?;
        Ok(())
    }

    pub(super) fn metadata(&self) -> Result<Metadata> {
        let db = self.cache()?;
        let mut data = Metadata::default();
        let mut statement = db.prepare("SELECT subject,tags FROM community")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            data.community.insert(
                serde_json::from_str(&row.get::<_, String>(0)?)?,
                serde_json::from_str(&row.get::<_, String>(1)?)?,
            );
        }
        let mut statement = db.prepare("SELECT assignments FROM personal WHERE id=1")?;
        if let Some(row) = statement.query([])?.next()? {
            data.personal =
                serde_json::from_str::<Vec<(Subject, Vec<String>)>>(&row.get::<_, String>(0)?)?
                    .into_iter()
                    .collect();
        }
        Ok(data)
    }
}

pub struct TagSync {
    pub pool: TrackPool,
    pub limit: usize,
    pub personal: bool,
    pub kinds: Vec<String>,
}

struct LastFm<'a> {
    key: &'a str,
    client: reqwest::Client,
    interval: tokio::time::Interval,
}

impl LastFm<'_> {
    async fn request(&mut self, method: &str, params: &[(&str, &str)]) -> Result<Value> {
        self.interval.tick().await;
        let response = self
            .client
            .get("https://ws.audioscrobbler.com/2.0/")
            .query(&[
                ("method", method),
                ("api_key", self.key),
                ("format", "json"),
            ])
            .query(params)
            .send()
            .await
            .map_err(|e| e.without_url())?;
        if !response.status().is_success() && response.status().as_u16() != 404 {
            return Err(format!("Last.fm {method} returned HTTP {}", response.status()).into());
        }
        let data: Value = response.json().await.map_err(|e| e.without_url())?;
        if let Some(code) = data.get("error") {
            if code == 6 && method.ends_with(".getTopTags") && method != "user.getTopTags" {
                return Ok(serde_json::json!({"toptags":{"tag":[]}}));
            }
            return Err(format!("Last.fm {method} failed ({code}): {}", data["message"]).into());
        }
        Ok(data)
    }

    async fn community(&mut self, subject: &Subject) -> Result<Tags> {
        let mut params = vec![];
        match subject {
            Subject::Artist(a) => params.push(("artist", a.as_str())),
            Subject::Track(a, t) | Subject::Album(a, t) => {
                params.push(("artist", a.as_str()));
                params.push((subject.kind(), t.as_str()));
            }
        }
        let data = self
            .request(&format!("{}.getTopTags", subject.kind()), &params)
            .await?;
        parse_community(&data)
    }

    async fn personal(
        &mut self,
        user: &str,
        progress: &mut impl FnMut(usize, usize) -> bool,
    ) -> Result<Personal> {
        let tags = self
            .request("user.getTopTags", &[("user", user), ("limit", "1000")])
            .await?;
        let mut result = Personal::new();
        let items = list(&tags["toptags"], "tag")?;
        for (n, item) in items.iter().enumerate() {
            let tag = item["name"].as_str().ok_or("Missing personal tag name")?;
            for kind in ["artist", "album", "track"] {
                for page in 1.. {
                    if !progress(n, items.len()) {
                        return Err("Stopped before replacing personal Last.fm tags".into());
                    }
                    let data = self
                        .request(
                            "user.getPersonalTags",
                            &[
                                ("user", user),
                                ("tag", tag),
                                ("taggingtype", kind),
                                ("limit", "200"),
                                ("page", &page.to_string()),
                            ],
                        )
                        .await?;
                    let items = &data["taggings"];
                    for row in list(&items[format!("{kind}s")], kind)? {
                        let name = row["name"]
                            .as_str()
                            .ok_or("Missing tagged item")?
                            .to_owned();
                        let artist = || {
                            row["artist"]["name"]
                                .as_str()
                                .or_else(|| row["artist"].as_str())
                                .map(str::to_owned)
                                .ok_or("Missing artist")
                        };
                        let subject = match kind {
                            "artist" => Subject::Artist(name),
                            "album" => Subject::Album(artist()?, name),
                            _ => Subject::Track(artist()?, name),
                        };
                        result
                            .entry(subject.normalized())
                            .or_default()
                            .push(clean(tag));
                    }
                    if page >= number(&items["@attr"]["totalPages"]).unwrap_or(1) {
                        break;
                    }
                }
            }
        }
        Ok(result)
    }
}

fn list<'a>(container: &'a Value, key: &str) -> Result<&'a [Value]> {
    match &container[key] {
        Value::Array(a) => Ok(a),
        item @ Value::Object(_) => Ok(std::slice::from_ref(item)),
        Value::Null
            if container.is_object()
                && (container.get("@attr").is_some() || container.get("#text").is_some()) =>
        {
            Ok(&[])
        }
        _ => Err(format!("Unexpected Last.fm {key} response").into()),
    }
}

fn number(value: &Value) -> Option<u32> {
    value
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| value.as_u64().and_then(|n| n.try_into().ok()))
}
fn parse_community(data: &Value) -> Result<Tags> {
    let mut tags = Tags::new();
    for item in list(&data["toptags"], "tag")? {
        let tag = clean(item["name"].as_str().ok_or("Missing Last.fm tag name")?);
        let count = number(&item["count"]).unwrap_or(0);
        tags.entry(tag)
            .and_modify(|n| *n = (*n).max(count))
            .or_insert(count);
    }
    Ok(tags)
}

fn pending_subjects(db: &Connection, library: &Library, options: &TagSync) -> Result<Vec<Subject>> {
    library.require_pool(options.pool)?;
    let mut pending = BTreeMap::new();
    for song in library.songs.iter().filter(|s| options.pool.includes(s)) {
        for subject in song.subjects() {
            if !options.kinds.is_empty() && !options.kinds.iter().any(|s| s == subject.kind()) {
                continue;
            }
            let entry = pending
                .entry(subject.normalized())
                .or_insert((0_u64, false, subject));
            entry.0 += song.stats.count;
            entry.1 |= options.pool == TrackPool::PreferLiked && !song.liked.is_empty();
        }
    }
    {
        let mut statement = db.prepare("SELECT subject FROM community WHERE fetched > ?")?;
        let mut rows = statement.query([now().saturating_sub(30 * 86400)])?;
        while let Some(row) = rows.next()? {
            pending.remove(&serde_json::from_str::<Subject>(&row.get::<_, String>(0)?)?);
        }
    }
    let mut work: Vec<_> = pending.into_values().collect();
    work.sort_by_key(|(count, priority, s)| {
        (!*priority, std::cmp::Reverse(*count), s.kind() != "artist")
    });
    Ok(work
        .into_iter()
        .take(options.limit)
        .map(|(_, _, s)| s)
        .collect())
}

/// Each successful lookup, including an empty one, is checkpointed before the next request.
pub async fn sync_tags(
    root: &Path,
    library: &Library,
    key: &str,
    user: &str,
    options: TagSync,
    mut progress: impl FnMut(usize, usize) -> bool,
) -> Result<usize> {
    if key.is_empty() {
        return Err("Set LASTFM_EDIT_API_KEY to import Last.fm tags".into());
    }
    let _lease = durable::try_lease(&root.join("index/tag-import.lock"))?
        .ok_or("A tag import is already running")?;
    let db = TagStore::new(root).cache()?;
    let work = pending_subjects(&db, library, &options)?;
    let mut api = LastFm {
        key,
        client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()?,
        interval: tokio::time::interval(Duration::from_millis(350)),
    };
    api.interval
        .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    if options.personal {
        let assignments = api.personal(user, &mut progress).await?;
        db.execute(
            "INSERT OR REPLACE INTO personal VALUES (1,?,?)",
            params![
                serde_json::to_string(&assignments.into_iter().collect::<Vec<_>>())?,
                now()
            ],
        )?;
    }
    let total = work.len();
    for (i, subject) in work.into_iter().enumerate() {
        if !progress(i, total) {
            return Ok(i);
        }
        let tags = api.community(&subject).await?;
        db.execute(
            "INSERT OR REPLACE INTO community VALUES (?,?,?)",
            params![
                serde_json::to_string(&subject.normalized())?,
                serde_json::to_string(&tags)?,
                now()
            ],
        )?;
    }
    Ok(total)
}

#[cfg(test)]
#[path = "tags_tests.rs"]
mod tests;
