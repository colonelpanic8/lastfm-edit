use super::{
    refresh_mixes, saved_needs_likes, saved_rules, PrivacyRequired, Rule, Settings, TrackPool,
};
use scrobble_store::playlists::{Group, Library};
use scrobble_store::FsStorage;

fn mixes() -> Vec<Rule> {
    ["Jazz", "Funk", "Folk"]
        .map(|name| Rule {
            name: name.into(),
            ..Rule::default()
        })
        .into()
}

#[tokio::test]
async fn privacy_prompts_do_not_block_other_mixes_and_still_fail_the_batch() {
    let mut synced = Vec::new();
    let error = refresh_mixes(mixes(), async |rule| {
        if rule.name != "Funk" {
            return Err(PrivacyRequired {
                url: format!("https://open.spotify.com/playlist/{}", rule.name),
            }
            .into());
        }
        synced.push(rule.name.clone());
        Ok(())
    })
    .await
    .unwrap_err();
    assert_eq!(synced, ["Funk"]);
    assert!(error.to_string().ends_with("Jazz, Folk"));
}

#[tokio::test]
async fn other_spotify_errors_stop_the_batch() {
    let mut attempted = Vec::new();
    let error = refresh_mixes(mixes(), async |rule| {
        attempted.push(rule.name.clone());
        Err("Spotify quota exceeded".into())
    })
    .await
    .unwrap_err();
    assert_eq!(attempted, ["Jazz"]);
    assert_eq!(error.to_string(), "Spotify quota exceeded");
}

#[tokio::test]
async fn saved_refresh_isolates_mixes_that_need_likes_and_rejects_ambiguous_names() {
    let dir = tempfile::tempdir().unwrap();
    let store = FsStorage::open(dir.path()).unwrap();
    let mut settings = Settings {
        playlists: mixes(),
        ..Default::default()
    };
    settings.playlists[1].pool = TrackPool::LikedOnly;
    settings.groups.push(Group {
        min_tag_tracks: 1,
        max_playlists: 3,
        ignore: vec![],
        template: Rule {
            name: "Top {tag} picks".into(),
            pool: TrackPool::PreferLiked,
            ..Default::default()
        },
    });
    settings.playlists[2].name = "Top folk picks".into();
    assert!(saved_needs_likes(&settings, None));
    assert!(!saved_needs_likes(&settings, Some("Jazz")));
    assert!(saved_needs_likes(&settings, Some("  FUNK ")));
    assert!(saved_needs_likes(&settings, Some("top  jazz Picks")));
    let mut library = Library::load(&store, settings).await.unwrap();
    let rules = saved_rules(&library, None).unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].name, "Jazz");
    assert_eq!(saved_rules(&library, Some(" JAZZ ")).unwrap(), rules);
    assert!(saved_rules(&library, Some("Funk")).unwrap().is_empty());
    library.settings.playlists.push(Rule {
        name: " jazz ".into(),
        ..Default::default()
    });
    assert!(saved_rules(&library, Some("Jazz")).is_err());
}

#[test]
fn cli_pools_work_for_local_previews_and_spotify_commands() {
    use clap::Parser;
    let parse = |args: &str| {
        crate::Cli::try_parse_from(args.split_whitespace())
            .unwrap()
            .command
    };
    let crate::Command::Playlist(mix) =
        parse("store playlist unplayed --pool liked-only --max-plays 0")
    else {
        panic!()
    };
    let rule = mix.rule("user").unwrap();
    assert_eq!(rule.pool, TrackPool::LikedOnly);
    assert_eq!((rule.min_plays, rule.max_plays), (0, Some(0)));
    let crate::Command::Spotify(args) =
        parse("store spotify mix first --pool prefer-liked --dry-run")
    else {
        panic!()
    };
    let super::Command::Mix { mix, dry_run: true } = args.command else {
        panic!()
    };
    assert_eq!(mix.rule("user").unwrap().pool, TrackPool::PreferLiked);
    let crate::Command::Spotify(args) = parse("store spotify sync --dry-run") else {
        panic!()
    };
    assert!(matches!(
        args.command,
        super::Command::Sync { pool: None, .. }
    ));
}
