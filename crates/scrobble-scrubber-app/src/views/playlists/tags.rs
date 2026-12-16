use super::*;
use scrobble_store::playlists::{split_tags, sync_tags, Subject, TagEdit, TagStore, TagSync};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

fn tag_edit(add: &str, hide: &str) -> TagEdit {
    TagEdit {
        add: split_tags(add),
        hide: split_tags(hide),
    }
}

#[component]
pub(super) fn Tags(
    snapshot: Snapshot,
    mut refresh: Signal<u32>,
    on_mix: EventHandler<(String, TrackPool)>,
) -> Element {
    let core = use_context::<CoreSignal>();
    let mut pool = use_signal(TrackPool::default);
    let mut search = use_signal(String::new);
    let mut tag_filter = use_signal(String::new);
    let mut limit = use_signal(|| 40usize);
    let mut selected = use_signal(BTreeSet::<Subject>::new);
    let mut bulk = use_signal(String::new);
    let mut editing = use_signal(|| None::<Subject>);
    let mut status = use_signal(String::new);
    let mut running = use_signal(|| false);
    let mut kind = use_signal(String::new);
    let mut batch = use_signal(|| 100usize);
    let mut personal = use_signal(|| false);
    let stop = use_hook(|| Arc::new(AtomicBool::new(false)));
    let cancel = stop.clone();
    let Some(Ok(app)) = core.read().clone() else {
        return rsx! {};
    };
    let library = snapshot.library.clone();
    let import = move |_| {
        let Some(Ok(core)) = core.read().clone() else {
            return;
        };
        let Some(key) = core.tag_api_key.clone() else {
            status.set("Set LASTFM_EDIT_API_KEY to import tags.".into());
            return;
        };
        let root = core.store_root.clone();
        let user = core.username.clone();
        let options = TagSync {
            pool: pool(),
            limit: batch(),
            personal: personal(),
            kinds: kind().split_whitespace().map(str::to_owned).collect(),
        };
        let library = library.clone();
        let stop = stop.clone();
        stop.store(false, Ordering::Relaxed);
        running.set(true);
        status.set(
            if personal() {
                "Importing personal Last.fm tags…"
            } else {
                "Checking tag coverage…"
            }
            .into(),
        );
        spawn(async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                sync_tags(&root, &library, &key, &user, options, |i, total| {
                    tx.send((i, total)).is_ok() && !stop.load(Ordering::Relaxed)
                })
                .await
            });
            while let Some((i, total)) = rx.recv().await {
                status.set(format!("Imported {i} of {total} entries…"));
            }
            status.set(match task.await {
                Ok(Ok(n)) => format!(
                    "Imported {n} community entries. Fresh entries are skipped for 30 days."
                ),
                Ok(Err(e)) => e.to_string(),
                Err(e) => e.to_string(),
            });
            running.set(false);
            refresh += 1;
        });
    };
    let library = &snapshot.library;
    let query = search().to_lowercase();
    let tag = tag_filter();
    let current = pool();
    let ready = library.require_pool(current).is_ok();
    let counts = &snapshot.pools[&current].tags;
    let terms = query.split_whitespace().collect::<Vec<_>>();
    let mut matches = library
        .songs
        .iter()
        .filter(|s| {
            ready
                && current.includes(s)
                && (tag.is_empty() || s.tags.contains_key(&tag))
                && (terms.is_empty() || {
                    let fields = format!(
                        "{} {} {}",
                        s.stats.artist,
                        s.stats.track,
                        s.albums.join(" ")
                    )
                    .to_lowercase();
                    terms.iter().all(|t| fields.contains(t))
                })
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|s| {
        (
            current == TrackPool::PreferLiked && s.liked.is_empty(),
            std::cmp::Reverse(s.stats.count),
        )
    });
    let count = matches.len();
    let tracks = track_count_label(count);
    let fetched = library.fetched;
    let root = app.store_root.clone();
    let selected_count = selected.read().len();
    let stale = library.unlinked.len();
    rsx! {
        section { class: "card mix",
            div { class: "row rediscover-heading",
                h2 { "Last.fm tags" }
                span { class: "muted", "{fetched} entries cached" }
            }
            pool::PoolChooser {
                snapshot: snapshot.clone(),
                pool: current,
                tags: true,
                disabled: running(),
                onchange: move |value| {
                    if value != current {
                        pool.set(value);
                        tag_filter.set(String::new());
                        selected.write().clear();
                        editing.set(None);
                        limit.set(40);
                        status.set(String::new());
                    }
                },
                onreload: move |_| {
                    selected.write().clear();
                    refresh += 1;
                },
            }
            div { class: "rediscover-controls",
                label {
                    "Import from"
                    select { onchange: move |e| kind.set(e.value()),
                        for (key, label) in [
                            ("", "All sources"),
                            ("artist", "Artists"),
                            ("album", "Albums"),
                            ("track", "Tracks"),
                        ]
                        {
                            option { value: key, selected: kind() == key, "{label}" }
                        }
                    }
                }
                label {
                    "Batch size"
                    select { onchange: move |e| batch.set(e.value().parse().unwrap_or(100)),
                        for n in [25, 100, 500, 2000] {
                            option { value: "{n}", selected: batch() == n, "{n}" }
                        }
                    }
                }
                label { class: "inline-check",
                    input {
                        r#type: "checkbox",
                        checked: personal(),
                        onchange: move |e| personal.set(e.checked()),
                    }
                    "Also import my Last.fm tags"
                }
                if running() {
                    button {
                        class: "btn",
                        onclick: move |_| cancel.store(true, Ordering::Relaxed),
                        "Stop import"
                    }
                } else {
                    button { class: "btn primary", disabled: !ready, onclick: import, "Import tags" }
                }
            }
            if !status().is_empty() {
                p { role: "status", "{status}" }
            }
        }
        section { class: "card mix",
            div { class: "row rediscover-heading",
                h2 { "Tag your music" }
                span { class: "muted", "{tracks}" }
            }
            div { class: "rediscover-controls",
                label {
                    "Search library"
                    input {
                        r#type: "search",
                        placeholder: "Artist, album or track",
                        oninput: move |e| {
                            search.set(e.value());
                            limit.set(40);
                        },
                    }
                }
                label {
                    "Filter by tag"
                    select {
                        onchange: move |e| {
                            tag_filter.set(e.value());
                            limit.set(40);
                        },
                        option { value: "", selected: tag.is_empty(), "All tags" }
                        for (name, n) in counts.iter() {
                            option { value: "{name}", selected: *name == tag, "{name} ({n})" }
                        }
                    }
                }
                if !tag.is_empty() {
                    button {
                        class: "btn primary",
                        onclick: move |_| on_mix.call((tag_filter(), current)),
                        "Make playlist"
                    }
                }
            }
            if stale > 0 {
                details {
                    summary { "{stale} local tag assignments no longer match this library" }
                    p { class: "muted",
                        "Check renamed or removed music. You can copy these tags to the corrected entry."
                    }
                    for subject in &library.unlinked {
                        div { class: "row",
                            span {
                                "{subject:?} · "
                                {library.edits[subject].add.join(", ")}
                            }
                            button {
                                class: "mix-link",
                                onclick: {
                                    let item = subject.clone();
                                    move |_| editing.set(Some(item.clone()))
                                },
                                "Edit tags"
                            }
                        }
                    }
                }
            }
            if selected_count > 0 {
                div { class: "row mix-bulk",
                    span { "{selected_count} selected" }
                    input {
                        r#type: "text",
                        placeholder: "Tags separated by commas",
                        oninput: move |e| bulk.set(e.value()),
                    }
                    button {
                        class: "btn",
                        disabled: split_tags(&bulk()).is_empty(),
                        onclick: move |_| {
                            let subjects = selected.read().iter().cloned().collect::<Vec<_>>();
                            let edit = tag_edit(&bulk(), "");
                            match TagStore::new(&root).update(&subjects, edit, true) {
                                Ok(()) => {
                                    bulk.set(String::new());
                                    selected.write().clear();
                                    refresh += 1;
                                }
                                Err(e) => status.set(e.to_string()),
                            }
                        },
                        "Add tags"
                    }
                    button {
                        class: "btn",
                        onclick: move |_| {
                            selected.write().clear();
                            bulk.set(String::new());
                        },
                        "Clear"
                    }
                }
            }
            for subject in editing() {
                Editor {
                    key: "{subject:?}",
                    subject: subject.clone(),
                    initial: library.edits.get(&subject.normalized()).cloned().unwrap_or_default(),
                    on_close: move |saved| {
                        editing.set(None);
                        if saved {
                            refresh += 1;
                        }
                    },
                }
            }
            for song in matches.iter().take(limit()) {
                {
                    let track = Subject::Track(song.stats.artist.clone(), song.stats.track.clone());
                    let checked = selected.read().contains(&track);
                    let mut subjects = song.subjects();
                    subjects.reverse();
                    rsx! {
                        div { class: "mix-track",
                            input {
                                r#type: "checkbox",
                                aria_label: "Select {song.stats.track}",
                                checked,
                                onchange: move |e| {
                                    if e.checked() {
                                        selected.write().insert(track.clone());
                                    } else {
                                        selected.write().remove(&track);
                                    }
                                },
                            }
                            div { class: "mix-body",
                                strong { "{song.stats.track}" }
                                span { class: "muted", {song_info(song)} }
                                div { class: "mix-chips",
                                    for (name, source) in &song.tags {
                                        button {
                                            class: if source.personal { "chip mine" } else { "chip" },
                                            title: "{source.source} · {source.strength}",
                                            onclick: {
                                                let name = name.clone();
                                                move |_| tag_filter.set(name.clone())
                                            },
                                            "{name}"
                                        }
                                    }
                                }
                                div { class: "row",
                                    for subject in subjects {
                                        button {
                                            class: "mix-link",
                                            onclick: {
                                                let subject = subject.clone();
                                                move |_| editing.set(Some(subject.clone()))
                                            },
                                            "Tag {subject.kind()}"
                                            if matches!(subject, Subject::Album(..)) {
                                                " · {subject.name()}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if count > limit() {
                button { class: "btn", onclick: move |_| limit += 40, "Show more" }
            }
        }
    }
}

#[component]
fn Editor(subject: Subject, initial: TagEdit, on_close: EventHandler<bool>) -> Element {
    let core = use_context::<CoreSignal>();
    let mut add = use_signal(|| initial.add.join(", "));
    let mut hide = use_signal(|| initial.hide.join(", "));
    let mut error = use_signal(String::new);
    rsx! {
        div { class: "mix-editor",
            strong { "Editing {subject.kind()} · {subject.name()}" }
            div { class: "rediscover-controls",
                label {
                    "Personal tags"
                    input {
                        initial_value: initial.add.join(", "),
                        placeholder: "driving, late night",
                        oninput: move |e| add.set(e.value()),
                    }
                }
                label {
                    "Hide tags"
                    input {
                        initial_value: initial.hide.join(", "),
                        placeholder: "Separate with commas",
                        oninput: move |e| hide.set(e.value()),
                    }
                }
                button {
                    class: "btn primary",
                    onclick: move |_| {
                        if let Some(Ok(core)) = core.read().clone() {
                            let edit = tag_edit(&add(), &hide());
                            match TagStore::new(&core.store_root)
                                .update(std::slice::from_ref(&subject), edit, false)
                            {
                                Ok(()) => on_close.call(true),
                                Err(e) => error.set(e.to_string()),
                            }
                        }
                    },
                    "Save locally"
                }
                button { class: "btn", onclick: move |_| on_close.call(false), "Cancel" }
            }
            if !error().is_empty() {
                p { role: "alert", "{error}" }
            }
        }
    }
}
