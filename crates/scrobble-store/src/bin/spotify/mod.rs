use clap::{Args, Subcommand};
use scrobble_store::playlists::{
    clean, sync_tags, Library, Ranking, Result, Rule, Settings, TagSync, TrackPool,
};
use scrobble_store::spotify::{uris, Connection, LibraryAccessRequired, Paths, PrivacyRequired};
use scrobble_store::FsStorage;
use std::path::Path;

#[derive(Args)]
pub(super) struct Arguments {
    #[command(flatten)]
    paths: Paths,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Connect or reconnect Spotify in a browser
    Login,
    /// Refresh the local copy of your Spotify Liked Songs
    SyncLikes,
    /// Refresh the original Forgotten Favorites playlist
    Sync {
        #[arg(long)]
        dry_run: bool,
        #[arg(long, value_enum)]
        pool: Option<TrackPool>,
    },
    /// Create or refresh a named mix, optionally saving its definition
    Mix {
        #[command(flatten)]
        mix: MixOptions,
        #[arg(long)]
        dry_run: bool,
    },
    /// Refresh saved playlists and automatic groups, or just one named playlist
    Saved {
        name: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args)]
pub(super) struct MixOptions {
    name: String,
    #[arg(long,value_enum,default_value_t=Ranking::Plays)]
    rank: Ranking,
    /// Choose the tracks to consider before ranking
    #[arg(long, value_enum, default_value_t = TrackPool::Scrobbles)]
    pool: TrackPool,
    /// Match any of these tags
    #[arg(long, value_delimiter = ',')]
    tag: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    require: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    exclude: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    personal: Vec<String>,
    #[arg(long, default_value_t = 0)]
    min_plays: u64,
    #[arg(long)]
    max_plays: Option<u64>,
    #[arg(long, default_value_t = 0)]
    min_gap_days: u64,
    #[arg(long)]
    first_played_days: Option<u64>,
    #[arg(long)]
    last_played_days: Option<u64>,
    #[arg(long)]
    per_artist: Option<usize>,
    #[arg(long, default_value_t = 50)]
    limit: usize,
    /// Save the definition for scheduled refreshes
    #[arg(long)]
    save: bool,
}

impl MixOptions {
    fn rule(&self, username: &str) -> Result<Rule> {
        let rule = Rule {
            name: self.name.trim().to_owned(),
            ranking: self.rank,
            pool: self.pool,
            include_any: self.tag.clone(),
            include_all: self.require.clone(),
            exclude: self.exclude.clone(),
            include_personal: self.personal.clone(),
            min_plays: self.min_plays,
            max_plays: self.max_plays,
            min_gap_days: self.min_gap_days,
            first_played_days: self.first_played_days,
            last_played_days: self.last_played_days,
            max_tracks_per_artist: self.per_artist,
            limit: self.limit,
            ..Default::default()
        };
        rule.validate()?;
        if self.save {
            Settings::save_rule(&Settings::path(username)?, &rule, false)?;
        }
        Ok(rule)
    }
}

#[derive(Args)]
pub(super) struct Tags {
    #[command(subcommand)]
    command: TagCommand,
}

#[derive(Subcommand)]
enum TagCommand {
    /// Fetch missing or stale tags for the most played subjects
    Sync {
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Which tracks to use for community tag lookups
        #[arg(long, value_enum, default_value_t = TrackPool::Scrobbles)]
        pool: TrackPool,
        /// Also import your own Last.fm tags
        #[arg(long)]
        personal: bool,
        #[arg(long,value_delimiter=',',value_parser=["artist","album","track"])]
        kind: Vec<String>,
    },
    List {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, value_enum, default_value_t = TrackPool::Scrobbles)]
        pool: TrackPool,
    },
}

pub(super) async fn local(cmd: &super::Command, username: &str, root: &Path) -> Result<()> {
    let pool = match cmd {
        super::Command::Playlist(mix) => mix.pool,
        super::Command::Tags(tags) => match tags.command {
            TagCommand::Sync { pool, .. } | TagCommand::List { pool, .. } => pool,
        },
        _ => unreachable!(),
    };
    let likes = if pool.needs_likes() {
        Paths::default().cached_likes()?
    } else {
        None
    };
    let library = Library::load_with_likes(
        &FsStorage::open(root)?,
        Settings::load(&Settings::path(username)?)?,
        likes,
    )
    .await?;
    match cmd {
        super::Command::Playlist(mix) => {
            let rule = mix.rule(username)?;
            let songs = library.generate(&rule, rand::random())?;
            let unit = if songs.len() == 1 { "track" } else { "tracks" };
            println!("{} ({} {unit})", rule.name, songs.len());
            for song in songs {
                let stats = &song.stats;
                let unit = if stats.count == 1 { "play" } else { "plays" };
                println!(
                    "{} — {} ({} {unit})",
                    stats.artist, stats.track, stats.count
                );
            }
        }
        super::Command::Tags(tags) => match &tags.command {
            TagCommand::Sync {
                limit,
                pool,
                personal,
                kind,
            } => {
                let key = std::env::var("LASTFM_EDIT_API_KEY")
                    .map_err(|_| "Set LASTFM_EDIT_API_KEY to import tags")?;
                let options = TagSync {
                    pool: *pool,
                    limit: *limit,
                    personal: *personal,
                    kinds: kind.clone(),
                };
                let n = sync_tags(root, &library, &key, username, options, |i, total| {
                    if i % 25 == 0 {
                        eprintln!("Imported {i}/{total}");
                    }
                    true
                })
                .await?;
                println!("Updated {n} community tag entries.");
            }
            TagCommand::List { limit, pool } => {
                library.require_pool(*pool)?;
                for (tag, n) in library.pool_tag_counts(*pool).iter().take(*limit) {
                    println!("{n:>6}  {tag}");
                }
            }
        },
        _ => unreachable!(),
    }
    Ok(())
}

fn like_progress(count: usize, total: usize) -> bool {
    if count.is_multiple_of(500) || count == total {
        eprintln!("Read {count} of {total} Liked Songs");
    }
    true
}

fn liked_group_may_match(settings: &Settings, name: Option<&str>) -> bool {
    settings.groups.iter().any(|g| {
        let template = &g.template;
        template.pool.needs_likes()
            && name.is_none_or(|name| {
                let pattern = clean(&template.name);
                let name = clean(name);
                let mut parts = pattern.split("{tag}");
                let prefix = parts.next().unwrap_or_default();
                parts
                    .last()
                    .is_some_and(|suffix| name.starts_with(prefix) && name.ends_with(suffix))
            })
    })
}

fn saved_needs_likes(settings: &Settings, name: Option<&str>) -> bool {
    settings
        .playlists
        .iter()
        .any(|r| r.pool.needs_likes() && name.is_none_or(|name| clean(&r.name) == clean(name)))
        || liked_group_may_match(settings, name)
}

fn saved_rules(library: &Library, name: Option<&str>) -> Result<Vec<Rule>> {
    let mut rules = library.expanded()?;
    if let Some(name) = name {
        rules.retain(|r| clean(&r.name) == clean(name));
    }
    if library.likes_synced_at.is_none() {
        // An unavailable group might manage the same Spotify playlist.
        rules.retain(|r| {
            !r.pool.needs_likes() && !liked_group_may_match(&library.settings, Some(&r.name))
        });
    }
    Ok(rules)
}

pub(super) async fn run(
    args: &Arguments,
    username: Option<&str>,
    data_dir: Option<&Path>,
) -> Result<()> {
    let connection = Connection::open(args.paths.clone())?;
    if matches!(args.command, Command::Login) {
        connection
            .login(|url| println!("Open this URL on this machine to connect Spotify:\n{url}"))
            .await?;
        println!("Connected to Spotify.");
        return Ok(());
    }
    if matches!(args.command, Command::SyncLikes) {
        let likes = connection
            .session()
            .await?
            .sync_likes(like_progress)
            .await?;
        println!(
            "Cached {} playable liked recordings.",
            likes.recording_count()
        );
        return Ok(());
    }
    let username = username
        .or(connection.username())
        .or_else(|| data_dir?.file_name()?.to_str())
        .ok_or("Set lastfm_username or pass --username")?;
    let root = match data_dir {
        Some(dir) => dir.to_owned(),
        None => dirs::data_dir()
            .ok_or("No data directory")?
            .join("scrobble-store")
            .join(username),
    };
    if !root.join("scrobbles").is_dir() {
        return Err(format!("No mirror found in {}", root.display()).into());
    }
    let settings = Settings::load(&Settings::path(username)?)?;
    let (single, legacy, preview, saved_name) = match &args.command {
        Command::Login | Command::SyncLikes => unreachable!(),
        Command::Sync { dry_run, pool } => {
            let mut rule = connection.legacy_rule();
            if let Some(pool) = pool {
                rule.pool = *pool;
            }
            (Some(rule), true, *dry_run, None)
        }
        Command::Mix { mix, dry_run } => (Some(mix.rule(username)?), false, *dry_run, None),
        Command::Saved { name, dry_run } => (None, false, *dry_run, name.as_deref()),
    };
    let mut session = connection.session().await?;
    let needs_likes = match &single {
        Some(rule) => rule.pool.needs_likes(),
        None => saved_needs_likes(&settings, saved_name),
    };
    let likes = if needs_likes {
        match session.sync_likes(like_progress).await {
            Ok(likes) => Some(likes),
            Err(e)
                if e.is::<LibraryAccessRequired>() && single.is_none() && saved_name.is_none() =>
            {
                eprintln!("Skipping saved mixes that depend on Liked Songs. {e}");
                None
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    let denied = needs_likes && likes.is_none();
    let library = Library::load_with_likes(&FsStorage::open(root)?, settings, likes).await?;
    let rules = if let Some(rule) = single {
        vec![rule]
    } else {
        let rules = saved_rules(&library, saved_name)?;
        if rules.is_empty() && !denied {
            return Err("No matching saved playlists".into());
        }
        rules
    };
    refresh_mixes(rules, async |rule| {
        let limit = rule.limit;
        rule.validate()?;
        if legacy {
            rule.limit = (limit * 2).min(100);
        }
        let songs = library.generate(rule, rand::random())?;
        println!("{}", rule.name);
        if songs.is_empty() {
            println!("No qualifying songs. Playlist left intact.");
            return Ok(());
        }
        let rows = session.review_pool(&songs, limit, rule.pool).await?;
        let tracks = uris(&rows, limit);
        for row in &rows {
            if preview || row.uri().is_none() {
                println!(
                    "{} — {} · {} {}",
                    row.artist,
                    row.title,
                    row.status(),
                    row.uri().unwrap_or_default()
                );
            }
        }
        if preview {
            println!("{} unique tracks would be synced.", tracks.len());
        } else if tracks.is_empty() {
            println!("No Spotify matches. Playlist left intact.");
        } else {
            let url = session
                .publish_pool(&rule.name, legacy, &tracks, rule.pool)
                .await?;
            println!("Synced {} tracks to {url}", tracks.len());
        }
        Ok(())
    })
    .await?;
    if denied {
        return Err(LibraryAccessRequired.into());
    }
    Ok(())
}

async fn refresh_mixes(
    rules: Vec<Rule>,
    mut refresh: impl AsyncFnMut(&mut Rule) -> Result<()>,
) -> Result<()> {
    let mut pending = Vec::new();
    for mut rule in rules {
        if let Err(error) = refresh(&mut rule).await {
            if !error.is::<PrivacyRequired>() {
                return Err(error);
            }
            eprintln!("{} — {error}", rule.name);
            pending.push(rule.name);
        }
    }
    if !pending.is_empty() {
        return Err(format!(
            "Make these playlists private in Spotify and retry — {}",
            pending.join(", ")
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/spotify_tests.rs"]
mod tests;
