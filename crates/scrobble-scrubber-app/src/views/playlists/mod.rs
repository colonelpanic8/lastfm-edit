mod composer;
mod review;
mod tags;

use crate::{background::run_off_ui_thread, CoreSignal};
use dioxus::prelude::*;
use scrobble_store::playlists::{Library, Rule, Settings};
use std::{path::PathBuf, sync::Arc};

fn track_count_label(count: usize) -> String {
    let unit = if count == 1 { "track" } else { "tracks" };
    format!("{count} {unit}")
}

#[derive(Clone)]
struct Snapshot {
    library: Arc<Library>,
    counts: Arc<Vec<(String, usize)>>,
    saved: Arc<Result<Vec<Rule>, String>>,
}
impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.library, &other.library)
    }
}

fn path(username: &str) -> scrobble_store::playlists::Result<PathBuf> {
    if let Some(dir) = crate::core::app_files_dir() {
        return Ok(dir
            .join("scrobble-store")
            .join(username)
            .join("playlists.toml"));
    }
    Settings::path(username)
}

#[component]
pub fn Workspace(tags: bool, on_mix: EventHandler<()>) -> Element {
    let core = use_context::<CoreSignal>();
    let mut refresh = use_signal(|| 0u32);
    let mut rule = use_signal(Rule::default);
    let library = use_resource(move || async move {
        let _ = refresh();
        let Some(Ok(core)) = core.read().clone() else {
            return Err("Library unavailable".to_owned());
        };
        let store = core.store.clone();
        let username = core.username.clone();
        run_off_ui_thread(async move {
            let settings = path(&username)
                .and_then(|path| Settings::load(&path))
                .map_err(|e| e.to_string())?;
            Library::load(&store, settings)
                .await
                .map(|l| {
                    let counts = l.tag_counts();
                    let saved = l.expanded().map_err(|e| e.to_string());
                    Snapshot {
                        library: Arc::new(l),
                        counts: Arc::new(counts),
                        saved: Arc::new(saved),
                    }
                })
                .map_err(|e| e.to_string())
        })
        .await
    });
    let data = library.read();
    match data.as_ref() {
        None => rsx! {
            section { class: "card muted", "Loading tracks and tags…" }
        },
        Some(Err(e)) => {
            rsx! {
                section { class: "card", role: "alert",
                    "{e}"
                    button { class: "btn", onclick: move |_| refresh += 1, "Retry" }
                }
            }
        }
        Some(Ok(snapshot)) => rsx! {
            if tags {
                tags::Tags {
                    snapshot: snapshot.clone(),
                    refresh,
                    on_mix: move |tag: String| {
                        rule.set(Rule {
                            name: tag.clone(),
                            include_any: vec![tag],
                            ..Default::default()
                        });
                        on_mix.call(());
                    },
                }
            } else {
                composer::Composer { snapshot: snapshot.clone(), refresh, rule }
            }
        },
    }
}
