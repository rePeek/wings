use serde_json::{Map, json};
use wings_session::{
    Entry, EntryId, EntryKind, Message, Session, SessionConfig, Timestamp, storage,
};

fn message(text: &str) -> EntryKind {
    EntryKind::Message(
        Message::new(
            "user",
            json!({"content": [{"type": "text", "text": text}]})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap(),
    )
}
fn session() -> Session {
    Session::new("Session", SessionConfig::new("/synthetic"))
}

#[test]
fn identity_is_persistent_and_names_are_not_identity() {
    let mut a = session();
    let b = session();
    assert_ne!(a.id(), b.id());
    let id = a.id();
    a.set_name("Renamed");
    let restored: Session = serde_json::from_value(serde_json::to_value(&a).unwrap()).unwrap();
    assert_eq!(restored.id(), id);
    assert_eq!(restored.name(), "Renamed");
}

#[test]
fn append_preserves_branches_and_explicit_empty_head() {
    let mut session = session();
    let root = session.append(message("root")).unwrap();
    let left = session.append(message("left")).unwrap();
    session.set_head(Some(root.clone())).unwrap();
    let right = session.append(message("right")).unwrap();
    assert_eq!(session.entries().len(), 3);
    assert_eq!(
        session
            .history_path()
            .unwrap()
            .iter()
            .map(|e| e.id())
            .collect::<Vec<_>>(),
        [&root, &right]
    );
    assert_eq!(session.path_to(Some(&left)).unwrap().len(), 2);
    assert!(session.entry(&left).is_some());
    session.set_head(None).unwrap();
    assert!(session.history_path().unwrap().is_empty());
    let other_root = session.append(message("new root")).unwrap();
    assert_eq!(session.entry(&other_root).unwrap().parent(), None);
}

#[test]
fn rejected_appends_and_unknown_head_leave_state_unchanged() {
    let mut session = session();
    let id = session.append(message("root")).unwrap();
    let before = session.clone();
    let duplicate = Entry::new(id.clone(), None, Timestamp::now(), message("duplicate"));
    assert!(session.append_entry(duplicate).is_err());
    let missing = EntryId::new("missing").unwrap();
    let orphan = Entry::new(
        EntryId::new("short-id").unwrap(),
        Some(missing.clone()),
        Timestamp::now(),
        message("orphan"),
    );
    assert!(session.append_entry(orphan).is_err());
    assert!(session.set_head(Some(missing.clone())).is_err());
    assert!(session.path_to(Some(&missing)).is_err());
    assert_eq!(session, before);
    assert!(EntryId::new("").is_err());
}

#[test]
fn structured_messages_and_opaque_entries_roundtrip_without_text_reduction() {
    let payload = json!({"role":"assistant","content":[
        {"type":"thinking","thinking":"synthetic","thinkingSignature":"opaque"},
        {"type":"toolCall","id":"call-1","name":"read","arguments":{"path":"file"}},
        {"type":"image","data":"synthetic","mimeType":"image/png"}],
        "model":"synthetic-model","provider":"synthetic","usage":{"input":2},
        "future":{"nested":[null,true,123]}});
    let message: Message = serde_json::from_value(payload.clone()).unwrap();
    assert_eq!(serde_json::to_value(&message).unwrap(), payload);
    let mut session = session();
    session.append(EntryKind::Message(message)).unwrap();
    session
        .append(EntryKind::Opaque {
            type_name: "future_record".into(),
            fields: json!({"opaque":payload}).as_object().unwrap().clone(),
        })
        .unwrap();
    let value = serde_json::to_value(&session).unwrap();
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<Session>(value.clone()).unwrap()).unwrap(),
        value
    );
    let mut invalid = Map::new();
    invalid.insert("role".into(), json!("override"));
    assert!(Message::new("user", invalid).is_err());
}

#[test]
fn storage_preserves_config_and_non_latest_head_and_overwrites_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.json");
    let mut session = session();
    let root = session.append(message("root")).unwrap();
    session.append(message("tail")).unwrap();
    session.set_head(Some(root)).unwrap();
    let mut config = SessionConfig::new("/synthetic/project");
    config.tools = Some(Vec::new());
    config.skills = None;
    config.extensions = Some(Vec::new());
    session.set_config(config);
    storage::save(&file, &session).unwrap();
    assert_eq!(storage::load(&file).unwrap(), session);
    session.set_name("Updated");
    session.set_head(None).unwrap();
    storage::save(&file, &session).unwrap();
    assert_eq!(storage::load(&file).unwrap(), session);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let target_directory = dir.path().join("directory");
    std::fs::create_dir(&target_directory).unwrap();
    assert!(storage::save(&target_directory, &session).is_err());
    assert_eq!(storage::load(&file).unwrap(), session);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn malformed_graphs_cannot_enter_through_deserialization() {
    let mut session = session();
    session.append(message("root")).unwrap();
    session.append(message("tail")).unwrap();
    let original = serde_json::to_value(&session).unwrap();
    for corruption in ["duplicate", "cycle", "orphan", "head", "role", "empty-id"] {
        let mut value = original.clone();
        match corruption {
            "duplicate" => value["entries"][1]["id"] = value["entries"][0]["id"].clone(),
            "cycle" => value["entries"][0]["parent"] = value["entries"][1]["id"].clone(),
            "orphan" => value["entries"][1]["parent"] = json!("absent"),
            "head" => value["head"] = json!("absent"),
            "role" => value["entries"][0]["kind"]["data"]["role"] = json!(""),
            "empty-id" => value["entries"][0]["id"] = json!(""),
            _ => unreachable!(),
        }
        assert!(
            serde_json::from_value::<Session>(value).is_err(),
            "{corruption}"
        );
    }
}

#[test]
fn storage_rejects_corruption_and_future_schema() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.json");
    assert!(storage::load(&file).is_err());
    for data in ["{", "{}", "{\"schema_version\":999}"] {
        std::fs::write(&file, data).unwrap();
        assert!(storage::load(&file).is_err());
    }
}
