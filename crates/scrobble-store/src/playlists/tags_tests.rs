use super::*;
use serde_json::json;

#[test]
fn community_counts_accept_numbers_strings_and_empty_results() {
    let values=parse_community(&json!({"toptags":{"tag":[{"name":"Rock","count":"25"},{"name":"rock","count":50},{"name":"Soul","count":20}]}})).unwrap();
    assert_eq!(
        values,
        Tags::from([("rock".into(), 50), ("soul".into(), 20)])
    );
    assert!(parse_community(&json!({"toptags":{"tag":[]}}))
        .unwrap()
        .is_empty());
    assert!(parse_community(&json!({"error":29})).is_err());
}

#[test]
fn community_refresh_never_overwrites_personal_tags_or_local_hides() {
    let dir = tempfile::tempdir().unwrap();
    crate::FsStorage::open(dir.path()).unwrap();
    let store = TagStore::new(dir.path());
    let subject = Subject::Artist("a".into());
    let db = store.cache().unwrap();
    let personal = vec![(subject.clone(), vec!["private"])];
    db.execute(
        "INSERT INTO personal VALUES(1,?,0)",
        [serde_json::to_string(&personal).unwrap()],
    )
    .unwrap();
    store
        .update(
            std::slice::from_ref(&subject),
            TagEdit {
                add: vec!["favorite".into()],
                hide: vec!["rock".into()],
            },
            false,
        )
        .unwrap();
    for strength in [60, 80] {
        db.execute(
            "INSERT OR REPLACE INTO community VALUES(?,?,0)",
            params![
                serde_json::to_string(&subject).unwrap(),
                json!({"rock":100,"folk":strength,"other":1}).to_string()
            ],
        )
        .unwrap();
        let mut song = super::super::Song {
            stats: crate::TrackStats {
                artist: "A".into(),
                track: "Song".into(),
                count: 1,
                first_uts: 1,
                last_uts: 1,
            },
            albums: vec![],
            tags: BTreeMap::new(),
            gap_verified: true,
            liked: vec![],
        };
        super::super::resolve_tags(
            &mut song,
            &store.metadata().unwrap(),
            &store.edits().unwrap(),
            &Default::default(),
        );
        assert_eq!(song.tags["folk"].strength, strength);
        assert!(song.tags["private"].personal && song.tags["favorite"].personal);
        assert_eq!(song.tags.len(), 3);
    }
}

#[tokio::test]
async fn tag_import_prioritizes_unplayed_likes_and_skips_fresh_lookups() {
    use crate::playlists::Settings;
    use crate::spotify::LikedSongs;
    let dir = tempfile::tempdir().unwrap();
    let store = crate::FsStorage::open(dir.path()).unwrap();
    let db = TagStore::new(dir.path()).cache().unwrap();
    let likes: LikedSongs = serde_json::from_value(json!({
        "account":"test", "fetched_at":1, "tracks":[{
            "credits":["Band"],
            "recording":{"uri":"spotify:track:new","artist":"Band","title":"Saved","album":"LP","exact":true}
        }]
    })).unwrap();
    let mut library = Library::load_with_likes(&store, Settings::default(), Some(likes))
        .await
        .unwrap();
    let mut popular = library.songs[0].clone();
    popular.stats.track = "Popular".into();
    popular.stats.count = 100;
    popular.liked.clear();
    library.songs.push(popular);
    let first_track = |pool| {
        pending_subjects(
            &db,
            &library,
            &TagSync {
                pool,
                limit: 1,
                personal: false,
                kinds: vec!["track".into()],
            },
        )
        .unwrap()
    };
    let saved = Subject::Track("Band".into(), "Saved".into());
    let played = Subject::Track("Band".into(), "Popular".into());
    assert_eq!(
        first_track(TrackPool::Scrobbles),
        std::slice::from_ref(&played)
    );
    assert_eq!(
        first_track(TrackPool::LikedOnly),
        std::slice::from_ref(&saved)
    );
    assert_eq!(
        first_track(TrackPool::PreferLiked),
        std::slice::from_ref(&saved)
    );
    db.execute(
        "INSERT INTO community VALUES(?,?,?)",
        params![
            serde_json::to_string(&saved.normalized()).unwrap(),
            "{}",
            now()
        ],
    )
    .unwrap();
    assert!(first_track(TrackPool::LikedOnly).is_empty());
    assert_eq!(first_track(TrackPool::PreferLiked), [played]);
}
