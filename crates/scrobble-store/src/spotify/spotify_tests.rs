use super::auth::callback_code;

#[test]
fn oauth_callback_accepts_only_the_matching_request() {
    assert_eq!(
        callback_code(
            "GET /callback?code=abc%2B123&state=expected HTTP/1.1",
            "expected"
        ),
        Some(Some("abc+123".into())),
    );
    assert_eq!(
        callback_code(
            "GET /callback?error=access_denied&state=expected HTTP/1.1",
            "expected"
        ),
        Some(None),
    );
    assert_eq!(
        callback_code("GET /callback?code=abc&state=other HTTP/1.1", "expected"),
        None,
    );
}

#[tokio::test]
async fn decisions_persist_across_sessions_and_duplicate_uris_are_skipped() {
    use super::*;
    use crate::TrackStats;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    fs::write(&config, "client_id='test'").unwrap();
    let connection = Connection::open(Paths {
        config: Some(config),
        cache_dir: Some(dir.path().into()),
        state_dir: Some(dir.path().into()),
    })
    .unwrap();
    let songs = ["A", "B", "C"].map(|title| Song {
        stats: TrackStats {
            artist: "Band".into(),
            track: title.into(),
            count: 1,
            first_uts: 1,
            last_uts: 1,
        },
        albums: vec![],
        tags: BTreeMap::new(),
        gap_verified: false,
        liked: vec![],
    });
    let decisions = songs
        .iter()
        .map(|s| Review {
            artist: s.stats.artist.clone(),
            title: s.stats.track.clone(),
            albums: vec![],
            candidates: vec![],
            liked_only: false,
            choice: if s.stats.track == "A" {
                Choice::Skip
            } else {
                Choice::Pin("spotify:track:original".into())
            },
        })
        .collect::<Vec<_>>();
    connection.save_choices(&decisions).unwrap();
    let mut session = Session {
        connection: &connection,
        state: State {
            client_id: "test".into(),
            account: "mock".into(),
            encrypted_refresh_token: String::new(),
            marker: Uuid::new_v4(),
            playlist_id: Some("legacy".into()),
        },
        access: String::new(),
    };
    let review = session
        .review(&songs.iter().collect::<Vec<_>>(), 3)
        .await
        .unwrap();
    assert_eq!(review, decisions);
    assert_eq!(uris(&review, 3), ["spotify:track:original"]);
    assert!(session.publish("mix", false, &[]).await.is_err());
    assert!(session
        .publish("Forgotten Favorites", false, &uris(&review, 3))
        .await
        .is_err());
    assert!(!dir.path().join("playlists.json").exists());
}

#[tokio::test]
async fn liked_recordings_take_precedence_over_catalog_cache_and_enforce_pool_on_pins() {
    use super::*;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    fs::write(&config, "client_id='test'").unwrap();
    let connection = Connection::open(Paths {
        config: Some(config),
        cache_dir: Some(dir.path().into()),
        state_dir: Some(dir.path().into()),
    })
    .unwrap();
    let session = Session {
        connection: &connection,
        state: State {
            client_id: "test".into(),
            account: "test".into(),
            encrypted_refresh_token: String::new(),
            marker: Uuid::new_v4(),
            playlist_id: None,
        },
        access: String::new(),
    };
    let candidate = |id: &str| Candidate {
        uri: format!("spotify:track:{id}"),
        title: "Song".into(),
        artist: "A".into(),
        album: "Album".into(),
        isrc: None,
        explicit: None,
        exact: true,
    };
    let mut song = Song {
        stats: crate::TrackStats {
            artist: "A".into(),
            track: "Song".into(),
            count: 2,
            first_uts: 1,
            last_uts: 2,
        },
        albums: vec!["Album".into()],
        tags: BTreeMap::new(),
        gap_verified: true,
        liked: vec![candidate("saved")],
    };
    let cache = Cache {
        account: "test".into(),
        tracks: BTreeMap::from([(
            serde_json::to_string(&("A", "Song")).unwrap(),
            Search {
                expires: now() + 3600,
                candidates: vec![candidate("catalog")],
            },
        )]),
    };
    write_private_json(&connection.cache_dir.join("candidates-v2.json"), &cache).unwrap();
    let rows = session.review(&[&song], 1).await.unwrap();
    assert_eq!(uris(&rows, 1), ["spotify:track:catalog"]);
    for pool in [TrackPool::LikedOnly, TrackPool::PreferLiked] {
        let rows = session.review_pool(&[&song], 1, pool).await.unwrap();
        assert_eq!(uris(&rows, 1), ["spotify:track:saved"]);
    }
    song.liked.push(candidate("other"));
    let mut rows = session
        .review_pool(&[&song], 1, TrackPool::LikedOnly)
        .await
        .unwrap();
    assert_eq!(rows[0].status(), "Ambiguous");
    assert!(uris(&rows, 1).is_empty());
    rows[0].choice = Choice::Pin("spotify:track:other".into());
    assert_eq!(uris(&rows, 1), ["spotify:track:other"]);
    connection.save_choices(&rows).unwrap();
    song.liked.pop();
    let mut rows = session
        .review_pool(&[&song], 1, TrackPool::LikedOnly)
        .await
        .unwrap();
    assert!(uris(&rows, 1).is_empty());
    assert!(rows[0].status().contains("outside Liked Songs"));
    rows[0].choice = Choice::Auto;
    assert_eq!(uris(&rows, 1), ["spotify:track:saved"]);
    rows[0].choice = Choice::Skip;
    assert!(uris(&rows, 1).is_empty());
}
