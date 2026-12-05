use serde_json::{Map, Value, json};
use wings_session::{Entry, EntryId, Message, Session, SessionConfig, Timestamp, storage};
fn session() -> Session {
    Session::new("Session", SessionConfig::new("/synthetic"))
}
fn payload(text: &str) -> Map<String, Value> {
    json!({"message":{"role":"user","content":[{"type":"text","text":text}]}})
        .as_object()
        .unwrap()
        .clone()
}
fn append(session: &mut Session, text: &str) -> EntryId {
    session.append("message", payload(text)).unwrap()
}

#[test]
fn identity_and_branches_and_empty_head_survive_storage() {
    let mut s = session();
    assert_ne!(s.id(), session().id());
    let id = s.id();
    s.set_name("Renamed");
    let root = append(&mut s, "root");
    let left = append(&mut s, "left");
    s.set_head(Some(root.clone())).unwrap();
    let right = append(&mut s, "right");
    assert_eq!(
        s.history_path()
            .unwrap()
            .iter()
            .map(|e| e.id())
            .collect::<Vec<_>>(),
        [&root, &right]
    );
    assert_eq!(s.path_to(Some(&left)).unwrap().len(), 2);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.json");
    let mut config = SessionConfig::new("/synthetic/project");
    config.tools = Some(vec![]);
    config.extensions = Some(vec![]);
    s.set_config(config);
    for head in [Some(left), None] {
        s.set_head(head).unwrap();
        storage::save(&file, &s).unwrap();
        let restored = storage::load(&file).unwrap();
        assert_eq!(restored, s);
        assert_eq!(restored.id(), id);
    }
    assert!(s.history_path().unwrap().is_empty());
    let other = append(&mut s, "other root");
    assert!(s.entry(&other).unwrap().parent_id().is_none());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let directory = dir.path().join("directory");
    std::fs::create_dir(&directory).unwrap();
    assert!(storage::save(&directory, &s).is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn invalid_graph_changes_are_atomic() {
    let mut s = session();
    let root = append(&mut s, "root");
    let before = s.clone();
    let duplicate = Entry::new(
        root,
        None,
        Timestamp::now(),
        "message",
        payload("duplicate"),
    )
    .unwrap();
    assert!(s.append_entry(duplicate).is_err());
    let missing = EntryId::new("missing").unwrap();
    let orphan = Entry::new(
        EntryId::new("short").unwrap(),
        Some(missing.clone()),
        Timestamp::now(),
        "custom",
        Map::new(),
    )
    .unwrap();
    assert!(s.append_entry(orphan).is_err());
    assert!(s.set_head(Some(missing.clone())).is_err());
    assert!(s.path_to(Some(&missing)).is_err());
    assert_eq!(s, before);
}

#[test]
fn entry_schema_is_pi_compatible_and_payload_is_not_interpreted() {
    for kind in ["message", "model_change", "future_type", "wings_merge"] {
        let raw = json!({"type":kind,"id":"short","parentId":null,"timestamp":"original-time",
            "message":{"role":"future_role","content":[{"type":"toolCall","arguments":{"x":1}}],"signature":"opaque"},
            "modelId":"model","future":{"nested":[null,true]}});
        let entry: Entry = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(serde_json::to_value(&entry).unwrap(), raw);
        assert_eq!(entry.kind(), kind);
        assert!(!entry.data().contains_key("type"));
        if kind == "message" {
            assert_eq!(entry.message().unwrap().unwrap().role(), "future_role");
        }
    }
    let mut fields = Map::new();
    fields.insert("role".into(), json!("override"));
    assert!(Message::new("user", fields).is_err());
    for key in ["id", "parentId", "timestamp", "type"] {
        let mut data = Map::new();
        data.insert(key.into(), Value::Null);
        assert!(
            Entry::new(
                EntryId::new("a").unwrap(),
                None,
                Timestamp::now(),
                "custom",
                data
            )
            .is_err()
        );
    }
    // Payload interpretation is opt-in, not part of graph validation.
    let malformed: Entry = serde_json::from_value(
        json!({"type":"message","id":"a","parentId":null,"timestamp":1,"message":null}),
    )
    .unwrap();
    assert!(malformed.message().is_err());
}

#[test]
fn malformed_graphs_and_envelopes_are_rejected() {
    let mut s = session();
    append(&mut s, "root");
    append(&mut s, "tail");
    let original = serde_json::to_value(&s).unwrap();
    for corruption in [
        "duplicate",
        "cycle",
        "orphan",
        "head",
        "empty-id",
        "empty-type",
        "missing-parent",
    ] {
        let mut v = original.clone();
        match corruption {
            "duplicate" => v["entries"][1]["id"] = v["entries"][0]["id"].clone(),
            "cycle" => v["entries"][0]["parentId"] = v["entries"][1]["id"].clone(),
            "orphan" => v["entries"][1]["parentId"] = json!("absent"),
            "head" => v["head"] = json!("absent"),
            "empty-id" => v["entries"][0]["id"] = json!(""),
            "empty-type" => v["entries"][0]["type"] = json!(""),
            "missing-parent" => {
                v["entries"][0].as_object_mut().unwrap().remove("parentId");
            }
            _ => unreachable!(),
        }
        assert!(
            serde_json::from_value::<Session>(v).is_err(),
            "{corruption}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.json");
    assert!(storage::load(&file).is_err());
    for data in ["{", "{}", "{\"schema_version\":999}"] {
        std::fs::write(&file, data).unwrap();
        assert!(storage::load(&file).is_err());
    }
}
