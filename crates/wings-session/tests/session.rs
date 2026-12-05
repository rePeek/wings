use serde_json::{Value, json};
use wings_session::{Entry, EntryId, Message, Session, SessionConfig, Timestamp, storage};
fn session() -> Session {
    Session::new("Session", SessionConfig::new("/synthetic"))
}
fn message(text: &str) -> Message {
    Message::new(
        "user",
        json!({"content":[{"type":"text","text":text}]})
            .as_object()
            .unwrap()
            .clone(),
    )
    .unwrap()
}
#[test]
fn branches_identity_and_storage() {
    let mut s = session();
    let id = s.id();
    assert_ne!(id, session().id());
    s.set_name("Renamed");
    let root = s.append(message("root")).unwrap();
    let left = s.append(message("left")).unwrap();
    s.set_head(Some(root.clone())).unwrap();
    let right = s.append(message("right")).unwrap();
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
        assert_eq!(storage::load(&file).unwrap(), s);
    }
    assert_eq!(s.id(), id);
    assert!(s.history_path().unwrap().is_empty());
    let other = s.append(message("other root")).unwrap();
    assert!(s.entry(&other).unwrap().parent_id().is_none());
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
fn invalid_changes_leave_state_unchanged() {
    let mut s = session();
    let id = s.append(message("root")).unwrap();
    let before = s.clone();
    assert!(
        s.append_entry(Entry::new(id, None, Timestamp::now(), message("duplicate")).unwrap())
            .is_err()
    );
    let missing = EntryId::new("missing").unwrap();
    assert!(
        s.append_entry(
            Entry::new(
                EntryId::new("a").unwrap(),
                Some(missing.clone()),
                Timestamp::now(),
                message("orphan")
            )
            .unwrap()
        )
        .is_err()
    );
    assert!(s.set_head(Some(missing.clone())).is_err());
    assert!(s.path_to(Some(&missing)).is_err());
    assert_eq!(s, before);
}
#[test]
fn messages_are_lossless_and_malformed_graphs_rejected() {
    let raw = json!({"role":"future_role","content":[{"type":"toolCall","arguments":{"x":1}}],"signature":"opaque","usage":{"input":1}});
    let msg: Message = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(serde_json::to_value(&msg).unwrap(), raw);
    let mut s = session();
    s.append(msg).unwrap();
    s.append(message("tail")).unwrap();
    let original = serde_json::to_value(&s).unwrap();
    for corruption in [
        "duplicate",
        "cycle",
        "orphan",
        "head",
        "empty-id",
        "role",
        "missing-parent",
    ] {
        let mut v = original.clone();
        match corruption {
            "duplicate" => v["entries"][1]["id"] = v["entries"][0]["id"].clone(),
            "cycle" => v["entries"][0]["parent_id"] = v["entries"][1]["id"].clone(),
            "orphan" => v["entries"][1]["parent_id"] = json!("absent"),
            "head" => v["head"] = json!("absent"),
            "empty-id" => v["entries"][0]["id"] = json!(""),
            "role" => v["entries"][0]["message"]["role"] = json!(""),
            "missing-parent" => {
                v["entries"][0].as_object_mut().unwrap().remove("parent_id");
            }
            _ => unreachable!(),
        }
        assert!(
            serde_json::from_value::<Session>(v).is_err(),
            "{corruption}"
        );
    }
    assert_eq!(serde_json::from_value::<Session>(original).unwrap(), s);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.json");
    assert!(storage::load(&file).is_err());
    for value in [Value::Null, json!({}), json!({"schema_version":999})] {
        std::fs::write(&file, value.to_string()).unwrap();
        assert!(storage::load(&file).is_err());
    }
    std::fs::write(file, "{").unwrap();
}
