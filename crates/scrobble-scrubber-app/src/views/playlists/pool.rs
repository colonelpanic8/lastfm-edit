use super::*;
use crate::model::fmt_ts;

pub(super) const OPTIONS: [(TrackPool, &str); 3] = [
    (TrackPool::Scrobbles, "All scrobbles"),
    (TrackPool::LikedOnly, "Liked Songs only"),
    (TrackPool::PreferLiked, "Prefer liked"),
];

#[component]
pub(super) fn PoolChooser(
    snapshot: Snapshot,
    pool: TrackPool,
    #[props(default)] tags: bool,
    #[props(default)] disabled: bool,
    onchange: EventHandler<TrackPool>,
    onreload: EventHandler<()>,
) -> Element {
    let mut busy = use_signal(|| false);
    let mut progress = use_signal(String::new);
    let mut failure = use_signal(String::new);
    let sync = move |connect: bool| {
        busy.set(true);
        failure.set(String::new());
        progress.set(if connect {
            "Complete Spotify login in your browser…".into()
        } else {
            "Reading Liked Songs…".into()
        });
        spawn(async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                if connect {
                    connect_spotify().await?;
                }
                let connection = Connection::open(Paths::default())?;
                let session = connection.session().await?;
                session
                    .sync_likes(|n, total| tx.send((n, total)).is_ok())
                    .await
            });
            while let Some((n, total)) = rx.recv().await {
                progress.set(format!("Reading Liked Songs… {n} of {total}"));
            }
            busy.set(false);
            progress.set(String::new());
            match task.await {
                Ok(Ok(_)) => onreload.call(()),
                Ok(Err(e)) => failure.set(e.to_string()),
                Err(e) => failure.set(e.to_string()),
            }
        });
    };
    let stats = &snapshot.pools[&pool];
    let tracks = track_count_label(stats.tracks);
    let tag_count = stats.tags.len();
    let tag_unit = if tag_count == 1 { "tag" } else { "tags" };
    let synced = snapshot.library.likes_synced_at;
    let ready = !pool.needs_likes() || synced.is_some();
    rsx! {
        div { class: "mix-pool",
            div { class: "row", role: "group", aria_label: "Track pool",
                strong { "Track pool" }
                for &(value, label) in &OPTIONS {
                    button {
                        class: if pool == value { "tab active" } else { "tab" },
                        aria_pressed: pool == value,
                        disabled: busy() || disabled,
                        onclick: move |_| {
                            failure.set(String::new());
                            onchange.call(value);
                        },
                        "{label}"
                    }
                }
                if ready {
                    span { class: "muted mix-pool-count", "{tracks} · {tag_count} {tag_unit}" }
                }
            }
            if tags {
                p { class: "muted",
                    if pool == TrackPool::PreferLiked {
                        "Browse and import tags for Liked Songs first, then other scrobbled tracks."
                    } else {
                        "Browse and import tags for this pool, starting with your most played tracks."
                    }
                }
            } else if pool.needs_likes() {
                p { class: "muted",
                    if pool == TrackPool::LikedOnly {
                        "Use only Spotify Liked Songs. Set Minimum plays to 1 to require a Last.fm scrobble."
                    } else {
                        "Rank Spotify Liked Songs first, then fill remaining slots from your scrobbles."
                    }
                }
            } else {
                p { class: "muted", "Use your Last.fm listening history. Leave tags blank to include every genre." }
            }
            if pool.needs_likes() {
                if cfg!(target_os = "linux") {
                    div { class: "row",
                        button {
                            class: "btn",
                            disabled: busy() || disabled,
                            onclick: move |_| {
                                let mut sync = sync;
                                sync(false);
                            },
                            "Sync Liked Songs"
                        }
                        if !busy() {
                            if let Some(time) = synced {
                                span { class: "muted",
                                    "{snapshot.library.liked_recordings} liked recordings · {fmt_ts(time)}"
                                }
                            } else {
                                span { class: "muted", "Sync to enable previews." }
                            }
                            if synced.is_none() || !failure().is_empty() {
                                button {
                                    class: "mix-link",
                                    disabled,
                                    onclick: move |_| {
                                        let mut sync = sync;
                                        sync(true);
                                    },
                                    "Connect Spotify & sync"
                                }
                            }
                        }
                    }
                } else if !ready {
                    p { class: "muted", "Sync Liked Songs in the Linux app to preview this pool." }
                }
                if let Some(error) = &snapshot.likes_error {
                    p { role: "alert", "Couldn’t read saved likes. {error}" }
                }
                if !failure().is_empty() {
                    p { role: "alert", "{failure}" }
                }
            }
            if busy() {
                p { role: "status", "{progress}" }
            }
        }
    }
}
