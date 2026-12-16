use super::review::SpotifyReview;
use super::*;
use scrobble_store::playlists::{split_tags, Group, Ranking};

const RANKINGS: [(Ranking, &str); 6] = [
    (Ranking::Plays, "Most played"),
    (Ranking::Recent, "Recently played"),
    (Ranking::Newest, "New discoveries"),
    (Ranking::DeepCuts, "Deep cuts"),
    (Ranking::Shuffle, "Shuffle"),
    (Ranking::Rediscover, "Rediscover"),
];

#[component]
pub(super) fn Composer(
    snapshot: Snapshot,
    mut refresh: Signal<u32>,
    mut rule: Signal<Rule>,
) -> Element {
    let core = use_context::<CoreSignal>();
    let mut status = use_signal(String::new);
    let mut preview = use_signal(|| None::<(Rule, Vec<Song>, u64)>);
    let mut generation = use_signal(|| 0u64);
    let mut revision = use_signal(|| 0u64);
    let mut min_tracks = use_signal(|| 30usize);
    let mut max_mixes = use_signal(|| 5usize);
    let mut ignore = use_signal(String::new);
    let current = rule();
    let library = &snapshot.library;
    let saved = snapshot.saved.as_ref();
    let is_saved = library
        .settings
        .playlists
        .iter()
        .any(|r| r.name.eq_ignore_ascii_case(current.name.trim()));
    let is_template = current.name.contains("{tag}");
    let is_group = library
        .settings
        .groups
        .iter()
        .any(|g| g.template.name.eq_ignore_ascii_case(current.name.trim()));
    let generated = saved.as_ref().is_ok_and(|rules| {
        rules
            .iter()
            .any(|r| r.name.eq_ignore_ascii_case(current.name.trim()))
    }) && !is_saved;
    let save = move |remove: bool| {
        let Some(Ok(core)) = core.read().clone() else {
            return;
        };
        match path(&core.username).and_then(|p| {
            if is_template {
                Settings::save_group(
                    &p,
                    Group {
                        template: rule(),
                        min_tag_tracks: min_tracks(),
                        max_playlists: max_mixes(),
                        ignore: split_tags(&ignore()),
                    },
                    remove,
                )
            } else {
                Settings::save_rule(&p, &rule(), remove)
            }
        }) {
            Ok(()) => {
                status.set(
                    if remove {
                        "Removed from saved mixes. Spotify is unchanged."
                    } else {
                        "Saved for future refreshes."
                    }
                    .into(),
                );
                refresh += 1;
            }
            Err(e) => status.set(e.to_string()),
        }
    };
    let library_for_preview = snapshot.library.clone();
    let build = move |_| {
        let rule = rule();
        let seed = uuid::Uuid::new_v4().as_u128() as u64;
        match library_for_preview.generate(&rule, seed) {
            Ok(rows) => {
                generation += 1;
                preview.set(Some((
                    rule,
                    rows.into_iter().cloned().collect(),
                    generation(),
                )));
                status.set(String::new());
            }
            Err(e) => status.set(e.to_string()),
        }
    };
    let counts = &snapshot.pools[&current.pool].tags;
    let needs_sync = current.pool.needs_likes() && library.likes_synced_at.is_none();
    rsx! {
        section { class: "card mix",
            div { class: "row rediscover-heading",
                h2 { "Build a playlist" }
                div { class: "row",
                    if let Ok(rules) = saved {
                        if !rules.is_empty() {
                            div { class: "rediscover-controls",
                                select {
                                    class: "mix-select",
                                    aria_label: "Load saved mix",
                                    key: "saved-{revision}",
                                    onchange: {
                                        let rules = rules.clone();
                                        move |e| {
                                            if let Some(r) = e.value().parse::<usize>().ok().and_then(|i| rules.get(i)) {
                                                rule.set(r.clone());
                                                revision += 1;
                                                preview.set(None);
                                                status.set(String::new());
                                            }
                                        }
                                    },
                                    option { value: "", selected:!rules.contains(&current), "Load saved mix…" }
                                    for (i, r) in rules.iter().enumerate() {
                                        option { value: "{i}", selected:*r==current, "{r.name}" }
                                    }
                                }
                            }
                        }
                    }
                    button {
                        class: "btn",
                        onclick: move |_| {
                            rule.set(Rule::default());
                            revision += 1;
                            preview.set(None);
                            status.set(String::new());
                        },
                        "New mix"
                    }
                }
            }
            pool::PoolChooser {
                snapshot: snapshot.clone(),
                pool: current.pool,
                onchange: move |pool| {
                    rule.write().pool = pool;
                    preview.set(None);
                    status.set(String::new());
                },
                onreload: move |_| {
                    preview.set(None);
                    refresh += 1;
                },
            }
            if let Err(e) = saved {
                p { role: "alert", "{e}" }
            }
            for version in [revision()] {
                div { class: "rediscover-controls", key: "main-{version}",
                    label {
                        "Playlist name"
                        input {
                            r#type: "text",
                            initial_value: current.name.clone(),
                            placeholder: "Late night",
                            oninput: move |e| rule.write().name = e.value(),
                        }
                    }
                    label {
                        "Order by"
                        select {
                            onchange: move |e| {
                                if let Ok(i) = e.value().parse::<usize>() {
                                    rule.write().ranking = RANKINGS[i].0;
                                }
                            },
                            for (i, (rank, label)) in RANKINGS.iter().enumerate() {
                                option {
                                    value: "{i}",
                                    selected: *rank == current.ranking,
                                    "{label}"
                                }
                            }
                        }
                    }
                    label {
                        "Tracks"
                        input {
                            r#type: "number",
                            min: "1",
                            max: "100",
                            value: "{current.limit}",
                            oninput: move |e| rule.write().limit = e.value().parse().unwrap_or(0),
                        }
                    }
                    label {
                        "Per artist"
                        input {
                            r#type: "number",
                            min: "1",
                            placeholder: "Any",
                            value: current.max_tracks_per_artist.map(|n| n.to_string()).unwrap_or_default(),
                            oninput: move |e| rule.write().max_tracks_per_artist = e.value().parse().ok(),
                        }
                    }
                }
            }
            div { class: "mix-chips",
                for (tag, count) in counts.iter().take(12) {
                    button {
                        class: if current.include_any.contains(tag) { "chip mine" } else { "chip" },
                        onclick: {
                            let tag = tag.clone();
                            move |_| {
                                let mut r = rule.write();
                                if r.include_any.contains(&tag) {
                                    r.include_any.retain(|t| *t != tag);
                                } else {
                                    r.include_any.push(tag.clone());
                                }
                                revision += 1;
                            }
                        },
                        "{tag} · {count}"
                    }
                }
            }
            div { class: "rediscover-controls", key: "tags-{revision}",
                for (i, (label, values)) in [
                    ("Any tag", &current.include_any),
                    ("All of these", &current.include_all),
                    ("Or my tags", &current.include_personal),
                    ("Exclude", &current.exclude),
                ]
                    .into_iter()
                    .enumerate()
                {
                    label { key: "{revision}-{i}",
                        "{label}"
                        input {
                            initial_value: values.join(", "),
                            placeholder: "Comma-separated tags",
                            oninput: move |e| {
                                let values = split_tags(&e.value());
                                let mut r = rule.write();
                                match i {
                                    0 => r.include_any = values,
                                    1 => r.include_all = values,
                                    2 => r.include_personal = values,
                                    _ => r.exclude = values,
                                }
                            },
                        }
                    }
                }
            }
            details {
                summary { "Listening history and tag strength" }
                div { class: "rediscover-controls",
                    label {
                        "Minimum plays"
                        input {
                            r#type: "number",
                            min: "0",
                            value: "{current.min_plays}",
                            oninput: move |e| rule.write().min_plays = e.value().parse().unwrap_or(0),
                        }
                    }
                    label {
                        "Maximum plays"
                        input {
                            r#type: "number",
                            min: "0",
                            placeholder: "Any",
                            value: current.max_plays.map(|n| n.to_string()).unwrap_or_default(),
                            oninput: move |e| rule.write().max_plays = e.value().parse().ok(),
                        }
                    }
                    label {
                        "Unplayed days"
                        input {
                            r#type: "number",
                            min: "0",
                            value: "{current.min_gap_days}",
                            oninput: move |e| rule.write().min_gap_days = e.value().parse().unwrap_or(0),
                        }
                    }
                    label {
                        "First heard within (days)"
                        input {
                            r#type: "number",
                            min: "0",
                            placeholder: "Any",
                            value: current.first_played_days.map(|n| n.to_string()).unwrap_or_default(),
                            oninput: move |e| rule.write().first_played_days = e.value().parse().ok(),
                        }
                    }
                    label {
                        "Last heard within (days)"
                        input {
                            r#type: "number",
                            min: "0",
                            placeholder: "Any",
                            value: current.last_played_days.map(|n| n.to_string()).unwrap_or_default(),
                            oninput: move |e| rule.write().last_played_days = e.value().parse().ok(),
                        }
                    }
                    label {
                        "Min. tag strength"
                        input {
                            r#type: "number",
                            min: "0",
                            value: "{current.min_strength}",
                            oninput: move |e| rule.write().min_strength = e.value().parse().unwrap_or(0),
                        }
                    }
                    if current.ranking == Ranking::Rediscover {
                        label {
                            "Time away · {current.gap_weight}%"
                            input {
                                r#type: "range",
                                min: "0",
                                max: "100",
                                value: "{current.gap_weight}",
                                oninput: move |e| rule.write().gap_weight = e.value().parse().unwrap_or(50),
                            }
                        }
                    }
                }
            }
            details { open: is_template,
                summary { "Generate one playlist per tag" }
                p { class: "muted",
                    "Use {{tag}} in the name, for example My {{tag}} mix. Save the group, then load individual mixes above."
                }
                div { class: "rediscover-controls",
                    label {
                        "Min. tracks per tag"
                        input {
                            r#type: "number",
                            min: "1",
                            value: "{min_tracks}",
                            oninput: move |e| min_tracks.set(e.value().parse().unwrap_or(0)),
                        }
                    }
                    label {
                        "Max. playlists"
                        input {
                            r#type: "number",
                            min: "1",
                            value: "{max_mixes}",
                            oninput: move |e| max_mixes.set(e.value().parse().unwrap_or(0)),
                        }
                    }
                    label {
                        "Ignore tags"
                        input {
                            key: "ignore-{revision}",
                            initial_value: ignore(),
                            placeholder: "Comma-separated tags",
                            oninput: move |e| ignore.set(e.value()),
                        }
                    }
                }
                for g in &library.settings.groups {
                    button {
                        class: "mix-link",
                        onclick: {
                            let g = g.clone();
                            move |_| {
                                rule.set(g.template.clone());
                                min_tracks.set(g.min_tag_tracks);
                                max_mixes.set(g.max_playlists);
                                ignore.set(g.ignore.join(", "));
                                revision += 1;
                                preview.set(None);
                            }
                        },
                        "Edit {g.template.name}"
                    }
                }
            }
            div { class: "row",
                if !is_template {
                    button { class: "btn primary", disabled: needs_sync, onclick: build,
                        if current.ranking == Ranking::Shuffle {
                            "Shuffle & preview"
                        } else {
                            "Preview tracks"
                        }
                    }
                }
                button {
                    class: "btn",
                    disabled: generated,
                    title: if generated { "Change the name to save a separate mix" } else { "" },
                    onclick: {
                        let mut save = save;
                        move |_| save(false)
                    },
                    if is_template {
                        "Save group"
                    } else if is_saved {
                        "Update saved mix"
                    } else {
                        "Save mix"
                    }
                }
                if is_saved || is_group {
                    button {
                        class: "btn",
                        onclick: {
                            let mut save = save;
                            move |_| save(true)
                        },
                        if is_group {
                            "Forget group"
                        } else {
                            "Forget mix"
                        }
                    }
                }
                button {
                    class: "mix-link",
                    onclick: move |_| {
                        refresh += 1;
                        preview.set(None);
                    },
                    "Reload library"
                }
            }
            if !status().is_empty() {
                p { role: "status", "{status}" }
            }
            if counts.is_empty() && !needs_sync {
                p { class: "muted", "Import Last.fm tags or add your own in the Tags tab." }
            }
        }
        for (r, songs, id) in preview.read().iter().filter(|(r, _, _)| *r == current) {
            div { key: "preview-{id}",
                if songs.is_empty() {
                    section { class: "card", "No matching tracks. Check tag coverage and filters." }
                } else {
                    SpotifyReview { songs: songs.clone(), name: r.name.clone(), pool: r.pool }
                }
            }
        }
    }
}
