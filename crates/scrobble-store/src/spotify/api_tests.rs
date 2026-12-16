use super::{http_client, Spotify};
use crate::playlists::TrackPool;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn request(listener: &TcpListener, response: Value) -> (String, Value) {
    respond(listener, "200 OK", response).await
}

async fn respond(listener: &TcpListener, status: &str, response: Value) -> (String, Value) {
    let (mut connection, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(&mut connection);
    let mut target = String::new();
    reader.read_line(&mut target).await.unwrap();
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.unwrap();
    let response = response.to_string();
    let reply = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{response}", response.len());
    connection.write_all(reply.as_bytes()).await.unwrap();
    (
        target,
        if length == 0 {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        },
    )
}

#[tokio::test]
async fn matches_the_recording_and_creates_or_recovers_one_private_playlist() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (target, _) = request(&listener, json!({"tracks":{"items":[
            {"uri":"spotify:track:live","name":"What’s Going On - Live","artists":[{"name":"Marvin Gaye"}]},
            {"uri":"spotify:track:cover","name":"What's Going On","artists":[{"name":"A Cover Band"}]},
            {"uri":"spotify:track:blocked","name":"What's Going On","artists":[{"name":"Marvin Gaye"}],"is_playable":false},
            {"uri":"spotify:track:original","name":"What’s Going On","artists":[{"name":"Marvin Gaye"}]}
        ]}})).await;
        assert!(target.starts_with("GET /v1/search?"));
        assert!(target.contains("limit=10"));
        let (target, _) = request(&listener, json!({"items":[]})).await;
        assert!(target.starts_with("GET /v1/me/playlists?"));
        let (target, value) = request(&listener, json!({"id":"managed"})).await;
        assert_eq!(target.trim(), "POST /v1/me/playlists HTTP/1.1");
        assert_eq!(
            value,
            json!({"name":"Forgotten Favorites","description":"marker","public":false})
        );
        let (target, _) = request(
            &listener,
            json!({"items":[
                {"id":"unrelated","description":"other","public":false},
                {"id":"managed","description":"marker","public":true}
            ]}),
        )
        .await;
        assert!(target.starts_with("GET /v1/me/playlists?"));
        for response in [
            json!({"id":"other","public":false}),
            json!({"id":"managed","public":true}),
            json!({"id":"managed","public":null}),
            json!({"id":"managed","public":false}),
        ] {
            let (target, _) = request(&listener, response).await;
            assert!(target.starts_with("GET /v1/playlists/managed?"));
        }
        let (target, value) = request(&listener, json!({"snapshot_id":"snapshot"})).await;
        assert_eq!(target.trim(), "PUT /v1/playlists/managed/items HTTP/1.1");
        assert_eq!(value, json!({"uris":["spotify:track:original"]}));
    });
    let client = http_client().unwrap();
    let spotify = Spotify {
        client: &client,
        access: "test",
        base: &base,
    };
    let results = spotify
        .search("Marvin Gaye", "What's Going On")
        .await
        .unwrap();
    let matched = super::best(&results, &[]).unwrap().uri.clone();
    let playlist = spotify
        .playlist("Forgotten Favorites", "marker")
        .await
        .unwrap();
    assert_eq!(
        spotify
            .playlist("Forgotten Favorites", "marker")
            .await
            .unwrap(),
        playlist
    );
    let mismatched = spotify
        .replace_tracks(&playlist, std::slice::from_ref(&matched))
        .await
        .unwrap_err();
    assert!(mismatched.to_string().contains("different playlist"));
    for _ in 0..2 {
        let refused = spotify
            .replace_tracks(&playlist, std::slice::from_ref(&matched))
            .await
            .unwrap_err();
        assert_eq!(
            refused
                .downcast_ref::<super::PrivacyRequired>()
                .unwrap()
                .url,
            "https://open.spotify.com/playlist/managed"
        );
    }
    spotify.replace_tracks(&playlist, &[matched]).await.unwrap();
    server.await.unwrap();
}

#[test]
fn album_and_recording_codes_resolve_duplicates_but_not_distinct_versions() {
    let track = |id: &str, title: &str, album: &str, isrc: &str| {
        json!({
            "uri":format!("spotify:track:{id}"),"name":title,
            "artists":[{"name":"One"},{"name":"Two"}],"album":{"name":album},"external_ids":{"isrc":isrc}
        })
    };
    let tracks = serde_json::from_value(json!([
        track("live", "Song - Live", "LP", "LIVE"),
        track("remix", "Song (Remix)", "LP", "REMIX"),
        track("single", "Song", "Single", "A"),
        track("lp", "Song", "LP", "B"),
        track("compilation", "Song", "Other", "B")
    ]))
    .unwrap();
    let options = super::candidates("One and Two", "Song", tracks);
    assert!(!options[0].exact && !options[1].exact);
    assert!(super::best(&options, &[]).is_none());
    assert_eq!(
        super::best(&options, &["LP".into()]).unwrap().uri,
        "spotify:track:lp"
    );
    assert!(super::best(&options[3..], &[]).is_some());
    let mut ambiguous = options.clone();
    ambiguous[4].album = "LP".into();
    ambiguous[4].isrc = Some("C".into());
    assert!(super::best(&ambiguous, &["LP".into()]).is_none());
}

#[tokio::test]
async fn named_refreshes_reuse_only_their_own_playlist_and_preserve_rediscover() {
    use crate::spotify::{Connection, Paths, State};
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("spotify.toml");
    std::fs::write(&config, "client_id='mock'").unwrap();
    let connection = Connection::open(Paths {
        config: Some(config),
        state_dir: Some(dir.path().into()),
        cache_dir: Some(dir.path().into()),
    })
    .unwrap();
    let mut state = State {
        client_id: "mock".into(),
        account: "test".into(),
        encrypted_refresh_token: String::new(),
        marker: uuid::Uuid::new_v4(),
        playlist_id: Some("legacy".into()),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut markers = std::collections::HashSet::new();
        for (i, id) in ["first", "second", "first"].iter().enumerate() {
            if i < 2 {
                let (path, _) = request(&listener, json!({"items":[]})).await;
                assert!(path.starts_with("GET /v1/me/playlists?"));
                let (path, body) = request(&listener, json!({"id":id})).await;
                assert!(path.starts_with("POST /v1/me/playlists "));
                assert_eq!(body["public"], false);
                assert!(markers.insert(body["description"].as_str().unwrap().to_owned()));
            }
            let (path, _) = request(&listener, json!({"id":id,"public":i == 0})).await;
            assert!(path.starts_with(&format!("GET /v1/playlists/{id}?")));
            if i == 0 {
                continue;
            }
            let (path, body) = request(&listener, json!({})).await;
            assert!(path.starts_with(&format!("PUT /v1/playlists/{id}/items ")));
            assert_eq!(body, json!({"uris":[format!("spotify:track:t{i}")]}));
        }
    });
    let client = http_client().unwrap();
    let spotify = Spotify {
        client: &client,
        access: "test",
        base: &base,
    };
    for (i, name) in ["Jazz", "Funk", " JAZZ "].iter().enumerate() {
        let result = connection
            .publish_to(
                &spotify,
                &mut state,
                name,
                false,
                &[format!("spotify:track:t{i}")],
                TrackPool::Scrobbles,
            )
            .await;
        if i == 0 {
            assert!(result.unwrap_err().is::<super::PrivacyRequired>());
        } else {
            let id = if i == 1 { "second" } else { "first" };
            assert_eq!(
                result.unwrap(),
                format!("https://open.spotify.com/playlist/{id}")
            );
        }
    }
    server.await.unwrap();
    assert_eq!(state.playlist_id.as_deref(), Some("legacy"));
}

fn test_session(
    root: &std::path::Path,
) -> (
    crate::spotify::Connection,
    crate::spotify::State,
    crate::spotify::Paths,
) {
    use crate::spotify::{Connection, Paths, State};
    let config = root.join("config.toml");
    std::fs::write(&config, "client_id='test'").unwrap();
    let paths = Paths {
        config: Some(config),
        state_dir: Some(root.join("state")),
        cache_dir: Some(root.join("cache")),
    };
    let connection = Connection::open(paths.clone()).unwrap();
    let state = State {
        client_id: "test".into(),
        account: "account".into(),
        encrypted_refresh_token: String::new(),
        marker: uuid::Uuid::new_v4(),
        playlist_id: None,
    };
    crate::spotify::write_private_json(&root.join("state/session.json"), &state).unwrap();
    (connection, state, paths)
}

#[test]
fn pinned_aliases_keep_lastfm_history_and_can_be_reviewed_offline() {
    use crate::playlists::Song;
    use crate::spotify::{uris, Choice};
    let dir = tempfile::tempdir().unwrap();
    let (connection, _, paths) = test_session(dir.path());
    let mut songs = vec![Song {
        stats: crate::TrackStats {
            artist: "An Alias".into(),
            track: "Original Name".into(),
            first_uts: 1,
            last_uts: 23,
            count: 12,
        },
        albums: vec![],
        gap_verified: true,
        tags: Default::default(),
        liked: vec![],
    }];
    let mut rows = connection.review_likes(&[&songs[0]]).unwrap();
    rows[0].liked_only = false;
    rows[0].choice = Choice::Pin("spotify:track:known".into());
    connection.save_choices(&rows).unwrap();
    let track = |id: &str, title: &str| {
        json!({
            "credits":["Band"], "recording":{
                "uri":format!("spotify:track:{id}"),"artist":"Band","title":title,"album":"LP","exact":true
            }
        })
    };
    crate::spotify::write_private_json(
        &dir.path().join("cache/liked-songs-v1.json"),
        &json!({"account":"account", "fetched_at":1234, "tracks":[
            track("known", "Reissue"), track("live", "Reissue (Live)")
        ]}),
    )
    .unwrap();
    paths.cached_likes().unwrap().unwrap().attach(&mut songs);
    assert_eq!(songs.len(), 2);
    assert_eq!(songs[0].stats.count, 12);
    assert_eq!(songs[0].liked[0].title, "Reissue");
    assert_eq!(songs[1].stats.count, 0);
    let review = connection.review_likes(&[&songs[0], &songs[1]]).unwrap();
    assert_eq!(review[0].status(), "Pinned");
    assert_eq!(
        uris(&review, 2),
        ["spotify:track:known", "spotify:track:live"]
    );
}

#[tokio::test]
async fn liked_song_pages_are_account_scoped_and_only_complete_syncs_replace_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let (connection, mut state, paths) = test_session(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let track = |id: &str| json!({"track":{"uri":format!("spotify:track:{id}"),"name":id,"artists":[{"name":"Band"}]}});
        let mut unavailable = track("blocked");
        unavailable["track"]["is_playable"] = json!(false);
        let mut local = track("local");
        local["track"]["is_local"] = json!(true);
        let page = json!({"offset":0,"total":7,"next":"https://untrusted.invalid/next",
            "items":[track("a"),null,{"track":null},unavailable,local]});
        let (target, _) = request(&listener, page.clone()).await;
        assert!(target.starts_with("GET /v1/me/tracks?limit=50&offset=0 "));
        let (target, _) = request(
            &listener,
            json!({"offset":5,"total":7,"next":null,"items":[track("b"),track("a")]}),
        )
        .await;
        assert!(target.starts_with("GET /v1/me/tracks?limit=50&offset=5 "));
        respond(&listener, "403 Forbidden", json!({})).await;
        request(&listener, page.clone()).await;
        request(&listener, page).await;
        request(
            &listener,
            json!({"offset":5,"total":7,"next":null,"items":[]}),
        )
        .await;
        request(
            &listener,
            json!({"offset":0,"total":0,"next":null,"items":[]}),
        )
        .await;
    });
    let spotify = Spotify {
        client: &connection.client,
        access: "test",
        base: &base,
    };
    let session = crate::spotify::Session {
        connection: &connection,
        state,
        access: "test".into(),
    };
    let mut checkpoints = Vec::new();
    let saved = session
        .sync_likes_from(&spotify, |i, n| {
            checkpoints.push((i, n));
            true
        })
        .await
        .unwrap();
    assert_eq!(checkpoints, [(5, 7), (7, 7)]);
    assert_eq!(saved.recording_count(), 2);
    let cached = || paths.cached_likes().unwrap().unwrap().recording_count();
    assert_eq!(cached(), 2);
    let error = session
        .sync_likes_from(&spotify, |_, _| true)
        .await
        .err()
        .unwrap();
    assert!(error.is::<super::LibraryAccessRequired>());
    assert_eq!(cached(), 2);
    assert!(session
        .sync_likes_from(&spotify, |_, _| false)
        .await
        .is_err());
    assert_eq!(cached(), 2);
    assert!(session
        .sync_likes_from(&spotify, |_, _| true)
        .await
        .is_err());
    assert_eq!(cached(), 2);
    session
        .sync_likes_from(&spotify, |_, _| true)
        .await
        .unwrap();
    assert_eq!(cached(), 0);
    state = session.state;
    state.account = "another-account".into();
    crate::spotify::write_private_json(&dir.path().join("state/session.json"), &state).unwrap();
    assert!(paths.cached_likes().unwrap().is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn liked_only_rechecks_every_uri_before_creating_or_replacing_a_playlist() {
    let dir = tempfile::tempdir().unwrap();
    let (connection, mut state, _) = test_session(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for response in [
            vec![true; 40],
            vec![false],
            vec![true; 40],
            vec![],
            vec![true],
        ] {
            let (target, _) = request(&listener, json!(response)).await;
            assert!(target.starts_with("GET /v1/me/library/contains?uris=spotify%3Atrack%3A"));
            assert!(target.matches("spotify%3Atrack%3A").count() <= 40);
        }
        let (target, _) = request(&listener, json!({"items":[]})).await;
        assert!(target.starts_with("GET /v1/me/playlists?"));
        let (target, _) = request(&listener, json!({"id":"liked"})).await;
        assert!(target.starts_with("POST /v1/me/playlists "));
        let (target, _) = request(&listener, json!({"id":"liked","public":false})).await;
        assert!(target.starts_with("GET /v1/playlists/liked?"));
        let (target, body) = request(&listener, json!({})).await;
        assert!(target.starts_with("PUT /v1/playlists/liked/items "));
        assert_eq!(body, json!({"uris":["spotify:track:t0"]}));
    });
    let spotify = Spotify {
        client: &connection.client,
        access: "test",
        base: &base,
    };
    let tracks = (0..41)
        .map(|i| format!("spotify:track:t{i}"))
        .collect::<Vec<_>>();
    for _ in 0..2 {
        let err = connection
            .publish_to(
                &spotify,
                &mut state,
                "Liked",
                false,
                &tracks,
                TrackPool::LikedOnly,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("left intact"));
        assert!(!dir.path().join("state/playlists.json").exists());
    }
    connection
        .publish_to(
            &spotify,
            &mut state,
            "Liked",
            false,
            &tracks[..1],
            TrackPool::LikedOnly,
        )
        .await
        .unwrap();
    server.await.unwrap();
}
