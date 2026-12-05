use wings::session_import::{SessionFormat, import};
use wings_session::{Session, SessionConfig, storage};

#[test]
fn application_dispatches_native_storage_and_pi_adapter() {
    let seed = Session::new("dispatch", SessionConfig::new("/synthetic"));
    let dir = std::env::temp_dir().join(format!("wings-import-{}", seed.id().as_uuid()));
    std::fs::create_dir(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let native = dir.join("wings.json");
    storage::save(&native, &seed).unwrap();
    assert_eq!(import(&native, SessionFormat::Wings).unwrap(), seed);
    let pi = dir.join("pi.jsonl");
    std::fs::write(&pi, concat!(
        "{\"type\":\"session\",\"version\":3,\"id\":\"source\",\"timestamp\":\"time\",\"cwd\":\"/synthetic\"}\n",
        "{\"type\":\"message\",\"id\":\"a\",\"parentId\":null,\"timestamp\":\"time\",\"message\":{\"role\":\"user\",\"content\":\"hello\"}}\n"
    )).unwrap();
    let converted = import(&pi, SessionFormat::Pi).unwrap();
    assert_eq!(converted.entries().len(), 1);
    assert_eq!(converted.head().unwrap().as_str(), "a");
    storage::save(&native, &converted).unwrap();
    assert_eq!(import(native, SessionFormat::Wings).unwrap(), converted);
}
