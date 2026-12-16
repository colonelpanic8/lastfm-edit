use super::{http_client, Spotify};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn request(listener: &TcpListener, response: Value) -> (String, Value) {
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
    let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{response}", response.len());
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
