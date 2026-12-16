use clap::{Args, Subcommand};
use scrobble_store::playlists::{sync_tags, Library, Ranking, Result, Rule, Settings, TagSync};
use scrobble_store::spotify::{uris, Connection, Paths, PrivacyRequired};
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
    /// Refresh the original Forgotten Favorites playlist
    Sync {
        #[arg(long)]
        dry_run: bool,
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
    /// Match any of these tags
    #[arg(long, value_delimiter = ',')]
    tag: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    require: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    exclude: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    personal: Vec<String>,
    #[arg(long, default_value_t = 1)]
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
        /// Also import your own Last.fm tags
        #[arg(long)]
        personal: bool,
        #[arg(long,value_delimiter=',',value_parser=["artist","album","track"])]
        kind: Vec<String>,
    },
    List {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

pub(super) async fn local(cmd: &super::Command, username: &str, root: &Path) -> Result<()> {
    let library = Library::load(
        &FsStorage::open(root)?,
        Settings::load(&Settings::path(username)?)?,
    )
    .await?;
    match cmd {
        super::Command::Playlist(mix) => {
            let rule = mix.rule(username)?;
            let songs = library.generate(&rule, rand::random())?;
            println!("{} ({} tracks)", rule.name, songs.len());
            for song in songs {
                println!(
                    "{} — {} ({} plays)",
                    song.stats.artist, song.stats.track, song.stats.count
                );
            }
        }
        super::Command::Tags(tags) => match &tags.command {
            TagCommand::Sync {
                limit,
                personal,
                kind,
            } => {
                let key = std::env::var("LASTFM_EDIT_API_KEY")
                    .map_err(|_| "Set LASTFM_EDIT_API_KEY to import tags")?;
                let options = TagSync {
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
            TagCommand::List { limit } => {
                for (tag, n) in library.tag_counts().iter().take(*limit) {
                    println!("{n:>6}  {tag}");
                }
            }
        },
        _ => unreachable!(),
    }
    Ok(())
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
    let library = Library::load(&FsStorage::open(root)?, settings).await?;
    let (rules, legacy, preview) = match &args.command {
        Command::Login => unreachable!(),
        Command::Sync { dry_run } => (vec![connection.legacy_rule()], true, *dry_run),
        Command::Mix { mix, dry_run } => (vec![mix.rule(username)?], false, *dry_run),
        Command::Saved { name, dry_run } => {
            let mut rules = library.expanded()?;
            if let Some(name) = name {
                rules.retain(|r| r.name.eq_ignore_ascii_case(name));
            }
            if rules.is_empty() {
                return Err("No matching saved playlists".into());
            }
            (rules, false, *dry_run)
        }
    };
    let mut session = connection.session().await?;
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
        let rows = session.review(&songs, limit).await?;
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
            let url = session.publish(&rule.name, legacy, &tracks).await?;
            println!("Synced {} tracks to {url}", tracks.len());
        }
        Ok(())
    })
    .await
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
