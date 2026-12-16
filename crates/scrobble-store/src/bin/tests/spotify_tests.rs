use super::{refresh_mixes, PrivacyRequired, Rule};

fn mixes() -> Vec<Rule> {
    ["Jazz", "Funk", "Folk"]
        .map(|name| Rule {
            name: name.into(),
            ..Rule::default()
        })
        .into()
}

#[tokio::test]
async fn privacy_prompts_do_not_block_other_mixes_and_still_fail_the_batch() {
    let mut synced = Vec::new();
    let error = refresh_mixes(mixes(), async |rule| {
        if rule.name != "Funk" {
            return Err(PrivacyRequired {
                url: format!("https://open.spotify.com/playlist/{}", rule.name),
            }
            .into());
        }
        synced.push(rule.name.clone());
        Ok(())
    })
    .await
    .unwrap_err();
    assert_eq!(synced, ["Funk"]);
    assert!(error.to_string().ends_with("Jazz, Folk"));
}

#[tokio::test]
async fn other_spotify_errors_stop_the_batch() {
    let mut attempted = Vec::new();
    let error = refresh_mixes(mixes(), async |rule| {
        attempted.push(rule.name.clone());
        Err("Spotify quota exceeded".into())
    })
    .await
    .unwrap_err();
    assert_eq!(attempted, ["Jazz"]);
    assert_eq!(error.to_string(), "Spotify quota exceeded");
}
