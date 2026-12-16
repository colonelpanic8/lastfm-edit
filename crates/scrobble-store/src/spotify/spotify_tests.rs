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
    });
    let decisions = songs
        .iter()
        .map(|s| Review {
            artist: s.stats.artist.clone(),
            title: s.stats.track.clone(),
            albums: vec![],
            candidates: vec![],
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
