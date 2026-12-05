use serde_json::{Value, json};
use wings_llm::pi::session::{Error, PiSession};
fn header() -> Value {
    json!({"type":"session","version":3,"id":"short","timestamp":"original-time","cwd":"/synthetic","extra":{"a":true}})
}
fn entry(id: &str, parent: Value, kind: &str) -> Value {
    json!({"type":kind,"id":id,"parentId":parent,"timestamp":"time","extra":[1,null]})
}
fn decode(records: &[Value]) -> Result<PiSession, Error> {
    PiSession::decode(std::io::Cursor::new(
        records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}
#[test]
fn names_prefer_latest_nonempty_metadata_then_first_user_text() {
    let user = |id: &str, content: Value| {
        let mut record = entry(id, Value::Null, "message");
        record["message"] = json!({"role":"user", "content":content});
        record
    };
    let info = |id: &str, name: Value| {
        let mut record = entry(id, Value::Null, "session_info");
        record["name"] = name;
        record
    };
    let records = vec![
        header(),
        user("u", json!("  First\n question  ")),
        info("old", json!("Old name")),
        info("new", json!(" New name ")),
        info("blank", json!("  ")),
        info("invalid", json!(42)),
    ];
    let native = decode(&records).unwrap();
    assert_eq!(native.to_session().unwrap().name(), "New name");
    assert_eq!(native.session_name(), "New name");
    let records = vec![
        header(),
        user("empty", json!([{"type":"image", "text":"not text"}])),
        user(
            "blocks",
            json!([{"type":"text","text":"  什么是\n"}, {"type":"image","data":"opaque"}, {"type":"text","text":"RTTI？"}]),
        ),
        user("later", json!("Not the first")),
    ];
    let native = decode(&records).unwrap();
    assert_eq!(native.to_session().unwrap().name(), "什么是 RTTI？");
    let native = decode(&[header(), user("long", json!("界".repeat(100)))]).unwrap();
    let name = native.session_name();
    assert_eq!(name.chars().count(), 80);
    assert!(name.ends_with('…'));
    assert_eq!(
        decode(&[header(), user("empty", json!(" \n "))])
            .unwrap()
            .session_name(),
        "Imported session"
    );
    assert_eq!(
        decode(&[header()]).unwrap().session_name(),
        "Imported session"
    );
    let wings = native.to_session().unwrap();
    let value = serde_json::to_value(&wings).unwrap();
    assert!(value.get("source").is_none());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wings.json");
    wings_session::storage::save(&path, &wings).unwrap();
    assert_eq!(wings_session::storage::load(path).unwrap(), wings);
}

#[test]
fn native_history_is_lossless_and_conversion_reconnects_branches() {
    let mut records = vec![header(), entry("meta", Value::Null, "model_change")];
    let mut root = entry("root", json!("meta"), "message");
    root["message"] = json!({"role":"user","content":"hello","future":{"x":1}});
    records.push(root);
    records.push(entry("edit", json!("root"), "context_edit"));
    let mut left = entry("left", json!("edit"), "message");
    left["message"] =
        json!({"role":"assistant","content":[{"type":"thinking","thinkingSignature":"opaque"}]});
    records.push(left);
    records.push(entry("branch", json!("root"), "compaction"));
    let mut right = entry("right", json!("branch"), "message");
    right["message"] = json!({"role":"toolResult","toolCallId":"call","content":[]});
    records.push(right);
    // Last native entry switches back to the left branch without a new message.
    records.push(entry("tail", json!("left"), "future_type"));
    let native = decode(&records).unwrap();
    assert_eq!(native.header(), &records[0]);
    assert_eq!(
        serde_json::to_value(native.entries()).unwrap(),
        json!(&records[1..])
    );
    let session = native.to_session().unwrap();
    assert_eq!(session.entries().len(), 3);
    assert_eq!(session.head().unwrap().as_str(), "left");
    assert_eq!(session.entries()[2].parent_id().unwrap().as_str(), "root");
    for (node, raw) in session
        .entries()
        .iter()
        .zip([&records[2], &records[4], &records[6]])
    {
        assert_eq!(
            serde_json::to_value(node.message()).unwrap(),
            raw["message"]
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wings.json");
    wings_session::storage::save(&path, &session).unwrap();
    assert_eq!(wings_session::storage::load(path).unwrap(), session);
    assert_eq!(native.entries().len(), 7); // Conversion did not mutate the native archive.
}
#[test]
fn metadata_only_is_empty_and_bad_messages_fail_only_conversion() {
    let native = decode(&[header(), entry("a", Value::Null, "custom_message")]).unwrap();
    let s = native.into_session().unwrap();
    assert!(s.entries().is_empty());
    assert!(s.head().is_none());
    let native = decode(&[header(), entry("a", Value::Null, "message")]).unwrap();
    assert!(native.to_session().is_err());
}
#[test]
fn malformed_files_are_rejected() {
    for records in [
        vec![header(), entry("a", json!("absent"), "custom")],
        vec![
            header(),
            entry("a", Value::Null, "custom"),
            entry("a", Value::Null, "custom"),
        ],
        vec![header(), entry("a", json!("a"), "custom")],
        vec![header(), header()],
        vec![header(), json!({"type":"message","id":"a"})],
    ] {
        assert!(matches!(decode(&records), Err(Error::Line { .. })));
    }
    for version in [1, 2, 4] {
        let mut h = header();
        h["version"] = json!(version);
        assert!(matches!(decode(&[h]), Err(Error::UnsupportedVersion(_))));
    }
    assert!(decode(&[]).is_err());
    assert!(decode(&[header()]).unwrap().entries().is_empty());
    let text = format!("{}\n\n{{", header());
    assert!(matches!(
        PiSession::decode(std::io::Cursor::new(text)),
        Err(Error::Line { line: 3, .. })
    ));
}
