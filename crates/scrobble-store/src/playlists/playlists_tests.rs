use super::*;
use crate::{CoverageMap, Provenanced, RecordSource, ScrobbleId, ScrobbleRecord, Segment};

const DAY: u64 = 86400;
const END: u64 = 1_700_000_000;

fn record(artist: &str, track: &str, album: &str, days: u64) -> ScrobbleRecord {
    let uts = END - days * DAY;
    ScrobbleRecord {
        id: ScrobbleId::new(uts, artist, track),
        uts,
        artist: artist.into(),
        track: track.into(),
        album: Some(album.into()),
        album_artist: Provenanced::Unknown,
        source: RecordSource::Api,
        fetched_at: END,
        deleted: false,
        v: 1,
    }
}

async fn store(root: &Path) -> FsStorage {
    let store = FsStorage::open(root).unwrap();
    store
        .append_scrobbles(&[
            record("A", "First", "EP", 20),
            record("A", "First", "LP", 10),
            record("A", "First", "LP", 9),
            record("A", "Second", "LP", 3),
            record("B", "Third", "LP", 12),
            record("B", "Third", "LP", 4),
        ])
        .await
        .unwrap();
    store
        .save_coverage(&CoverageMap::from_segments([Segment::new(
            END - 30 * DAY,
            END + 1,
            END,
        )]))
        .await
        .unwrap();
    store
}

fn rule() -> Rule {
    Rule {
        name: "Mix".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn tags_survive_reindex_inherit_across_releases_and_allow_track_exceptions() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path()).await;
    let tags = TagStore::new(dir.path());
    let artist = Subject::Artist("a".into());
    let album = Subject::Album("A".into(), "EP".into());
    let second = Subject::Track("A".into(), "Second".into());
    tags.update(
        &[artist, Subject::Artist("b".into())],
        TagEdit {
            add: split_tags("Hip-Hop, jazz"),
            hide: vec![],
        },
        true,
    )
    .unwrap();
    tags.update(
        &[album],
        TagEdit {
            add: split_tags("Late Night"),
            hide: vec![],
        },
        true,
    )
    .unwrap();
    tags.update(
        std::slice::from_ref(&second),
        TagEdit {
            add: vec![],
            hide: split_tags("JAZZ"),
        },
        false,
    )
    .unwrap();
    store.reindex().await.unwrap();
    let mut settings = Settings::default();
    settings.aliases.insert("hip-hop".into(), "hip hop".into());
    let library = Library::load(&store, settings).await.unwrap();
    assert_eq!(library.songs.len(), 3);
    let first = &library.songs[0];
    assert_eq!(first.stats.count, 3);
    assert_eq!(first.albums, ["LP", "EP"]);
    assert_eq!(first.tags["late night"].source, "Local · album");
    assert!(!library.songs[1].tags.contains_key("jazz"));
    assert!(!library.songs[2].tags.contains_key("late night"));
    let filter = Rule {
        include_all: split_tags("hip hop"),
        include_personal: split_tags("Jazz"),
        exclude: split_tags("late night"),
        ..rule()
    };
    assert_eq!(library.generate(&filter, 0).unwrap(), [&library.songs[2]]);
    tags.update(&[second], TagEdit::default(), false).unwrap();
    assert!(Library::load(&store, Settings::default())
        .await
        .unwrap()
        .songs[1]
        .tags
        .contains_key("jazz"));
}

#[tokio::test]
async fn ranking_limits_and_gaps_use_the_same_filtered_library() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path()).await;
    let library = Library::load(&store, Settings::default()).await.unwrap();
    let titles = |rule: Rule| {
        library
            .generate(&rule, 42)
            .unwrap()
            .into_iter()
            .map(|s| s.stats.track.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(rule()), ["First", "Third", "Second"]);
    assert_eq!(
        titles(Rule {
            ranking: Ranking::Recent,
            max_tracks_per_artist: Some(1),
            ..rule()
        }),
        ["Second", "Third"]
    );
    assert_eq!(
        titles(Rule {
            ranking: Ranking::Newest,
            first_played_days: Some(12),
            ..rule()
        }),
        ["Second", "Third"]
    );
    assert_eq!(
        titles(Rule {
            ranking: Ranking::DeepCuts,
            max_plays: Some(2),
            limit: 1,
            ..rule()
        }),
        ["Second"]
    );
    let shuffle = Rule {
        ranking: Ranking::Shuffle,
        ..rule()
    };
    assert_eq!(titles(shuffle.clone()), titles(shuffle));
    let forgotten = Rule {
        ranking: Ranking::Rediscover,
        min_gap_days: 5,
        ..rule()
    };
    assert_eq!(titles(forgotten.clone()), ["First"]);
    store
        .save_coverage(&CoverageMap::from_segments([Segment::new(
            END - 6 * DAY,
            END + 1,
            END,
        )]))
        .await
        .unwrap();
    let partial = Library::load(&store, Settings::default()).await.unwrap();
    assert!(partial.generate(&forgotten, 42).unwrap().is_empty());
    assert_eq!(partial.generate(&rule(), 42).unwrap().len(), 3);
}

#[tokio::test]
async fn saving_and_removing_a_rule_preserves_auto_groups_and_rejects_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path()).await;
    let path = dir.path().join("playlists.toml");
    std::fs::write(
        &path,
        r#"
        [aliases]
        jazzy = "jazz"
        [[groups]]
        min_tag_tracks = 2
        max_playlists = 1
        ignore = ["ignore"]
        [groups.template]
        name = "My {tag}"
        ranking = "recent"
    "#,
    )
    .unwrap();
    TagStore::new(dir.path())
        .update(
            &[Subject::Artist("A".into())],
            TagEdit {
                add: split_tags("jazzy, ignore"),
                hide: vec![],
            },
            true,
        )
        .unwrap();
    Settings::save_rule(&path, &rule(), false).unwrap();
    let mut library = Library::load(&store, Settings::load(&path).unwrap())
        .await
        .unwrap();
    let rules = library.expanded().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[1].name, "My jazz");
    assert_eq!(
        library.generate(&rules[1], 0).unwrap()[0].stats.track,
        "Second"
    );
    library.settings.playlists.push(Rule {
        name: "my  JAZZ".into(),
        ..rule()
    });
    assert!(library.expanded().is_err());
    Settings::save_rule(&path, &rule(), true).unwrap();
    let remaining = Settings::load(&path).unwrap();
    assert!(remaining.playlists.is_empty());
    assert_eq!(remaining.groups.len(), 1);
}

fn likes() -> LikedSongs {
    use serde_json::json;
    let recording = |id: &str, artist: &str, title: &str| {
        json!({
            "credits":[artist, "Guest"],
            "recording":{
                "uri":format!("spotify:track:{id}"), "artist":format!("{artist}, Guest"),
                "title":title,"album":"LP","exact":true
            }
        })
    };
    serde_json::from_value(json!({
        "account":"test", "fetched_at":END, "tracks":[
            recording("single","a","Se-cond!"),
            recording("new","C","New"),
            recording("alt","A","First (Live)")
        ]
    }))
    .unwrap()
}

#[tokio::test]
async fn pools_apply_before_ranking_caps_and_limits_without_inventing_scrobbles() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path()).await;
    let liked = Rule {
        pool: TrackPool::LikedOnly,
        ..rule()
    };
    let plain = Library::load(&store, Settings::default()).await.unwrap();
    for pool in [TrackPool::PreferLiked, TrackPool::LikedOnly] {
        assert!(plain
            .generate(&Rule { pool, ..rule() }, 0)
            .unwrap_err()
            .to_string()
            .contains("Sync Spotify"));
    }
    let library = Library::load_with_likes(&store, Settings::default(), Some(likes()))
        .await
        .unwrap();
    let titles = |rule: Rule| {
        library
            .generate(&rule, 1)
            .unwrap()
            .into_iter()
            .map(|s| s.stats.track.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(rule()), ["First", "Third", "Second"]);
    assert_eq!(titles(liked.clone()), ["Second", "New", "First (Live)"]);
    assert_eq!(
        titles(Rule {
            pool: TrackPool::PreferLiked,
            limit: 3,
            max_tracks_per_artist: Some(1),
            ..rule()
        }),
        ["Second", "New", "Third"]
    );
    assert_eq!(
        titles(Rule {
            limit: 1,
            ..liked.clone()
        }),
        ["Second"]
    );
    assert_eq!(
        titles(Rule {
            min_plays: 1,
            ..liked.clone()
        }),
        ["Second"]
    );
    assert_eq!(
        titles(Rule {
            max_plays: Some(0),
            ..liked.clone()
        }),
        ["New", "First (Live)"]
    );
    assert_eq!(
        titles(Rule {
            ranking: Ranking::Rediscover,
            ..liked.clone()
        }),
        ["Second"]
    );
    assert_eq!(
        titles(Rule {
            last_played_days: Some(u64::MAX),
            ..liked.clone()
        }),
        ["Second"]
    );
    assert_eq!(
        titles(Rule {
            first_played_days: Some(u64::MAX),
            ..liked
        }),
        ["Second"]
    );
    assert_eq!(store.scrobble_count(None).await.unwrap(), 6);
}

#[tokio::test]
async fn saved_pools_and_tag_groups_include_personal_tags_on_unplayed_likes() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path()).await;
    let path = dir.path().join("playlists.toml");
    std::fs::write(&path, "[[playlists]]\nname='Old mix'\n").unwrap();
    let tags = TagStore::new(dir.path());
    for (subject, tag) in [
        (Subject::Artist("A".into()), "all A"),
        (Subject::Album("C".into(), "LP".into()), "practice"),
        (Subject::Track("A".into(), "Second".into()), "practice"),
        (Subject::Artist("B".into()), "unliked"),
    ] {
        tags.update(
            &[subject],
            TagEdit {
                add: split_tags(tag),
                hide: vec![],
            },
            true,
        )
        .unwrap();
    }
    let mix = Rule {
        pool: TrackPool::PreferLiked,
        ..rule()
    };
    Settings::save_rule(&path, &mix, false).unwrap();
    Settings::save_group(
        &path,
        Group {
            min_tag_tracks: 1,
            max_playlists: 10,
            ignore: vec![],
            template: Rule {
                pool: TrackPool::LikedOnly,
                name: "Liked {tag}".into(),
                ..rule()
            },
        },
        false,
    )
    .unwrap();
    let settings = Settings::load(&path).unwrap();
    assert_eq!(settings.playlists[0].pool, TrackPool::Scrobbles);
    assert_eq!(settings.playlists[1], mix);
    let library = Library::load_with_likes(&store, settings, Some(likes()))
        .await
        .unwrap();
    let rules = library.expanded().unwrap();
    assert_eq!(rules.len(), 4);
    assert!(library.unlinked.is_empty());
    let practice = rules.iter().find(|r| r.name == "Liked practice").unwrap();
    assert_eq!(practice.pool, TrackPool::LikedOnly);
    let songs = library.generate(practice, 1).unwrap();
    assert_eq!(songs.len(), 2);
    assert_eq!(songs[1].stats.count, 0);
    assert_eq!(songs[1].liked[0].uri, "spotify:track:new");
    assert!(songs[1].tags["practice"].personal);
    assert!(!rules.iter().any(|r| r.name == "Liked unliked"));
}
