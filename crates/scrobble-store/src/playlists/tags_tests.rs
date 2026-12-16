use super::*;
use serde_json::json;

#[test]
fn community_counts_accept_numbers_strings_and_empty_results() {
    let values=parse_community(&json!({"toptags":{"tag":[{"name":"Rock","count":"25"},{"name":"rock","count":50},{"name":"Soul","count":20}]}})).unwrap();
    assert_eq!(
        values,
        Tags::from([("rock".into(), 50), ("soul".into(), 20)])
    );
    assert!(parse_community(&json!({"toptags":{"tag":[]}}))
        .unwrap()
        .is_empty());
    assert!(parse_community(&json!({"error":29})).is_err());
}

#[test]
fn community_refresh_never_overwrites_personal_tags_or_local_hides() {
    let dir = tempfile::tempdir().unwrap();
    crate::FsStorage::open(dir.path()).unwrap();
    let store = TagStore::new(dir.path());
    let subject = Subject::Artist("a".into());
    let db = store.cache().unwrap();
    let personal = vec![(subject.clone(), vec!["private"])];
    db.execute(
        "INSERT INTO personal VALUES(1,?,0)",
        [serde_json::to_string(&personal).unwrap()],
    )
    .unwrap();
    store
        .update(
            std::slice::from_ref(&subject),
            TagEdit {
                add: vec!["favorite".into()],
                hide: vec!["rock".into()],
            },
            false,
        )
        .unwrap();
    for strength in [60, 80] {
        db.execute(
            "INSERT OR REPLACE INTO community VALUES(?,?,0)",
            params![
                serde_json::to_string(&subject).unwrap(),
                json!({"rock":100,"folk":strength,"other":1}).to_string()
            ],
        )
        .unwrap();
        let mut song = super::super::Song {
            stats: crate::TrackStats {
                artist: "A".into(),
                track: "Song".into(),
                count: 1,
                first_uts: 1,
                last_uts: 1,
            },
            albums: vec![],
            tags: BTreeMap::new(),
            gap_verified: true,
        };
        super::super::resolve_tags(
            &mut song,
            &store.metadata().unwrap(),
            &store.edits().unwrap(),
            &Default::default(),
        );
        assert_eq!(song.tags["folk"].strength, strength);
        assert!(song.tags["private"].personal && song.tags["favorite"].personal);
        assert_eq!(song.tags.len(), 3);
    }
}
