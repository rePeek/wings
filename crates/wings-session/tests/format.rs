use serde_json::{Value, json};
use wings_session::{Error, SessionFormat, import, storage};

fn header() -> Value {
    json!({"type":"session","version":3,"id":"short-source-id","timestamp":"2026-01-01T00:00:00Z","cwd":"/synthetic","parentSession":"original.jsonl","future":{"nested":[null,true]}})
}
fn record(id: &str, parent: Value, kind: &str) -> Value {
    json!({"type":kind,"id":id,"parentId":parent,"timestamp":"2026-01-01T00:00:01Z","future":{"signature":"opaque"}})
}
fn write(path: &std::path::Path, records: &[Value]) {
    std::fs::write(
        path,
        records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
}

#[test]
fn pi_to_wings_preserves_every_record_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let pi = dir.path().join("pi.jsonl");
    let wings = dir.path().join("wings.json");
    let mut records = vec![header()];
    let mut message = record("a", Value::Null, "message");
    message["message"] = json!({"role":"assistant","content":[{"type":"thinking","thinkingSignature":"opaque"},{"type":"toolCall","id":"call","arguments":{"x":[1,true]}}],"usage":{"input":2},"future":null});
    records.push(message);
    let mut model = record("b", json!("a"), "model_change");
    model["provider"] = json!("provider");
    model["modelId"] = json!("model");
    records.push(model);
    let mut thinking = record("c", json!("a"), "thinking_level_change");
    thinking["thinkingLevel"] = json!("high");
    records.push(thinking);
    for kind in [
        "compaction",
        "branch_summary",
        "custom_message",
        "context_edit",
        "custom",
        "usage",
        "label",
        "session_info",
        "future_type",
    ] {
        let id = format!("id-{kind}");
        let mut entry = record(&id, json!("a"), kind);
        entry["payload"] = json!({"unknown":[null,{"x":1}]});
        records.push(entry);
    }
    write(&pi, &records);
    let mut session = import(&pi, SessionFormat::Pi).unwrap();
    assert_eq!(session.source(), Some(&records[0]));
    assert_eq!(session.entries().len(), records.len() - 1);
    for (entry, raw) in session.entries().iter().zip(&records[1..]) {
        assert_eq!(serde_json::to_value(entry).unwrap(), *raw);
        assert_eq!(entry.id().as_str(), raw["id"].as_str().unwrap());
    }
    assert!(session.entries()[0].message().unwrap().is_some());
    assert_eq!(session.history_path().unwrap().len(), 2);
    for head in [Some(session.entries()[1].id().clone()), None] {
        session.set_head(head).unwrap();
        storage::save(&wings, &session).unwrap();
        let snapshot: Value = serde_json::from_slice(&std::fs::read(&wings).unwrap()).unwrap();
        assert_eq!(snapshot["session"]["entries"], json!(&records[1..]));
        assert_eq!(import(&wings, SessionFormat::Wings).unwrap(), session);
        assert_eq!(storage::load(&wings).unwrap(), session);
    }
}

#[test]
fn pi_rejects_malformed_records_with_line_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pi.jsonl");
    for records in [
        vec![header(), record("a", json!("absent"), "custom")],
        vec![
            header(),
            record("a", Value::Null, "custom"),
            record("a", Value::Null, "custom"),
        ],
        vec![header(), record("a", json!("a"), "custom")],
        vec![header(), header()],
        vec![header(), json!({"type":"message","id":"a"})],
    ] {
        write(&path, &records);
        assert!(matches!(
            import(&path, SessionFormat::Pi),
            Err(Error::PiLine { .. })
        ));
    }
    std::fs::write(&path, format!("{}\n\n{{", header())).unwrap();
    assert!(matches!(
        import(&path, SessionFormat::Pi),
        Err(Error::PiLine { line: 3, .. })
    ));
    for version in [1, 2, 4] {
        let mut h = header();
        h["version"] = json!(version);
        write(&path, &[h]);
        assert!(matches!(
            import(&path, SessionFormat::Pi),
            Err(Error::UnsupportedPiVersion(_))
        ));
    }
    write(&path, &[header()]);
    assert!(import(&path, SessionFormat::Pi).unwrap().head().is_none());
    std::fs::write(&path, "\n").unwrap();
    assert!(import(&path, SessionFormat::Pi).is_err());
}
