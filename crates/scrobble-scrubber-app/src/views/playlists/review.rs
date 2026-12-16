use super::*;
use scrobble_store::spotify::{uris, Choice, PrivacyRequired, Review};

#[component]
pub(super) fn SpotifyReview(songs: Vec<Song>, name: String, pool: TrackPool) -> Element {
    let mut busy = use_signal(|| false);
    let mut message = use_signal(String::new);
    let mut review = use_signal(Vec::<Review>::new);
    let mut url = use_signal(String::new);
    let mut dirty = use_signal(|| false);
    let mut published = use_signal(|| false);
    let login = move |_| {
        busy.set(true);
        message.set("Complete login in your browser…".into());
        spawn(async move {
            let result = run_off_ui_thread(connect_spotify()).await;
            message.set(match result {
                Ok(()) => "Spotify connected.".into(),
                Err(e) => e.to_string(),
            });
            busy.set(false);
        });
    };
    let preview = songs.clone();
    let check = move |_| {
        let preview = preview.clone();
        busy.set(true);
        message.set("Checking recordings on Spotify…".into());
        spawn(async move {
            let result = run_off_ui_thread(async move {
                let connection = Connection::open(Paths::default())?;
                let songs = preview.iter().collect::<Vec<_>>();
                if pool == TrackPool::LikedOnly {
                    return connection.review_likes(&songs);
                }
                let session = connection.session().await?;
                session.review_pool(&songs, songs.len(), pool).await
            })
            .await;
            match result {
                Ok(rows) => {
                    review.set(rows);
                    message.set(String::new());
                }
                Err(e) => message.set(e.to_string()),
            }
            busy.set(false);
        });
    };
    let playlist = name.clone();
    let publish = move |_| {
        let playlist = playlist.clone();
        let tracks = uris(&review.read(), 100);
        busy.set(true);
        message.set("Publishing to Spotify…".into());
        spawn(async move {
            let result = run_off_ui_thread(async move {
                let connection = Connection::open(Paths::default())?;
                let mut session = connection.session().await?;
                session.publish_pool(&playlist, false, &tracks, pool).await
            })
            .await;
            match result {
                Ok(link) => {
                    url.set(link);
                    message.set("Playlist refreshed.".into());
                    published.set(true);
                }
                Err(e) => {
                    if let Some(required) = e.downcast_ref::<PrivacyRequired>() {
                        url.set(required.url.clone());
                        message.set("No tracks were written. Open the playlist, choose Make private in its menu, then click Publish to Spotify again.".into());
                    } else {
                        message.set(e.to_string());
                    }
                }
            }
            busy.set(false);
        });
    };
    let tracks = track_count_label(songs.len());
    let matched = uris(&review.read(), 100).len();
    let matches_label = if matched == 1 {
        "unique match"
    } else {
        "unique matches"
    };
    rsx! {
        section { class: "card mix",
            div { class: "row rediscover-heading",
                h2 { "{name}" }
                span { class: "muted", "{tracks}" }
            }
            if cfg!(target_os = "linux") {
                div { class: "row",
                    if review.read().is_empty() {
                        button {
                            class: "btn primary",
                            disabled: busy(),
                            onclick: check,
                            "Check Spotify matches"
                        }
                        button {
                            class: "mix-link",
                            disabled: busy(),
                            onclick: login,
                            "Connect Spotify"
                        }
                    } else {
                        button {
                            class: "btn primary",
                            disabled: busy() || dirty() || matched == 0 || published(),
                            onclick: publish,
                            "Publish to Spotify"
                        }
                        if dirty() {
                            button {
                                class: "btn",
                                disabled: busy(),
                                onclick: move |_| {
                                    match Connection::open(Paths::default())
                                        .and_then(|c| c.save_choices(&review.read()))
                                    {
                                        Ok(()) => {
                                            dirty.set(false);
                                            message.set("Recording choices saved.".into());
                                        }
                                        Err(e) => message.set(e.to_string()),
                                    }
                                },
                                "Save recording choices"
                            }
                        }
                        span { class: "muted",
                            "{matched} {matches_label}. Unresolved tracks are skipped."
                        }
                    }
                }
                if !review.read().is_empty() {
                    p { class: "muted",
                        "Spotify may create an empty public playlist. Publishing replaces the tracks in this mix only after Spotify confirms it’s private."
                    }
                }
            }
            if !message().is_empty() {
                p { role: "status", "{message}" }
            }
            if !url().is_empty() {
                a { href: "{url}", target: "_blank", "Open playlist on Spotify ↗" }
            }
            for (i, song) in songs.iter().enumerate() {
                div { class: "mix-track",
                    span { class: "muted", "{i+1}" }
                    div { class: "mix-body",
                        strong { "{song.stats.track}" }
                        span { class: "muted", {song_info(song)} }
                        div { class: "mix-chips",
                            for (tag, source) in &song.tags {
                                span {
                                    class: if source.personal { "chip mine" } else { "chip" },
                                    title: "{source.source} · {source.strength}",
                                    "{tag}"
                                }
                            }
                        }
                        if let Some(row) = review.read().get(i) {
                            details { open: row.uri().is_none() && row.choice != Choice::Skip,
                                summary {
                                    "{row.status()}"
                                    if let Some(uri) = row.uri() {
                                        " · {uri}"
                                    }
                                }
                                div { class: "row",
                                    button {
                                        class: "btn",
                                        disabled: busy(),
                                        onclick: move |_| {
                                            review.write()[i].choice = Choice::Auto;
                                            dirty.set(true);
                                            published.set(false);
                                        },
                                        "Automatic"
                                    }
                                    button {
                                        class: "btn",
                                        disabled: busy(),
                                        onclick: move |_| {
                                            review.write()[i].choice = Choice::Skip;
                                            dirty.set(true);
                                            published.set(false);
                                        },
                                        "Skip"
                                    }
                                    input {
                                        r#type: "text",
                                        placeholder: "Paste Spotify track URL or URI",
                                        disabled: busy(),
                                        onchange: move |e| {
                                            let value = e.value();
                                            let id = value
                                                .trim()
                                                .trim_start_matches("https://open.spotify.com/track/")
                                                .trim_start_matches("spotify:track:")
                                                .split('?')
                                                .next()
                                                .unwrap_or("");
                                            if id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
                                                let uri = format!("spotify:track:{id}");
                                                if !review.read()[i].allows_pin(&uri) {
                                                    message.set("Choose a recording from this song’s liked versions.".into());
                                                    return;
                                                }
                                                review.write()[i].choice = Choice::Pin(uri);
                                                dirty.set(true);
                                                published.set(false);
                                            } else {
                                                message.set("Enter a valid Spotify track link or URI.".into());
                                            }
                                        },
                                    }
                                }
                                for item in &row.candidates {
                                    div { class: "row mix-candidate",
                                        button {
                                            class: "btn",
                                            disabled: busy(),
                                            onclick: {
                                                let uri = item.uri.clone();
                                                move |_| {
                                                    review.write()[i].choice = Choice::Pin(uri.clone());
                                                    dirty.set(true);
                                                    published.set(false);
                                                }
                                            },
                                            if row.uri() == Some(item.uri.as_str()) {
                                                "Selected"
                                            } else {
                                                "Choose"
                                            }
                                        }
                                        a { href: "{item.uri}", "{item.artist} — {item.title} ↗" }
                                        span { class: "muted",
                                            "{item.album}"
                                            if item.explicit == Some(true) {
                                                " · Explicit"
                                            }
                                            if let Some(isrc) = &item.isrc {
                                                " · {isrc}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
