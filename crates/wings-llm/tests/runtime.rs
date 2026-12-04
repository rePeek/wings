use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
use wings_llm::pi::{probe, protocol::Prompt};
use wings_llm::{LaunchOptions, PiRuntime, RuntimeState};

fn fixture() -> (tempfile::TempDir, LaunchOptions) {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("pi-fixture");
    fs::write(&script, r#"#!/usr/bin/env bash
if [[ "$1" == "--version" ]]; then echo 1.6.0; exit; fi
printf '%s\n' "$@" > "$PWD/args"
streaming=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
  type=$(printf '%s' "$line" | sed -n 's/.*"type":"\([^"]*\)".*/\1/p')
  case "$type" in
    get_state) data='{"sessionId":"memory","isStreaming":false,"isCompacting":false}' ;;
    get_available_models) data='{"models":[]}' ;;
    prompt)
      streaming=1
      printf '%s\n' '{"type":"agent_start"}' '{"type":"message_update","delta":"hello"}'
      data='{}' ;;
    abort)
      if [[ "$streaming" == 1 ]]; then printf '%s\n' '{"type":"agent_end"}'; fi
      streaming=0
      data='{}' ;;
    *) data='{}' ;;
  esac
  printf '{"id":"%s","type":"response","command":"%s","success":true,"data":%s}\n' "$id" "$type" "$data"
done
"#).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let mut options = LaunchOptions::new(script, dir.path());
    options.limits.events = 1;
    (dir, options)
}

#[tokio::test]
async fn singleton_lifecycle_agent_events_and_failures() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let (dir, options) = fixture();
        let info = probe::probe(
            options.executable.to_string_lossy().into(),
            tokio::time::Instant::now() + Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(info.version, "1.6.0");
        let mut runtime = PiRuntime::new();
        assert_eq!(runtime.state(), RuntimeState::Stopped);
        let mut events = runtime.start(options.clone()).await.unwrap();
        let consumer = tokio::spawn(async move {
            let mut types = Vec::new();
            while let Some(event) = events.recv().await {
                types.push(event.raw()["type"].as_str().unwrap().to_owned());
            }
            types
        });
        runtime.client().unwrap().ready().await.unwrap();
        assert_eq!(runtime.state(), RuntimeState::Ready);
        assert!(runtime.start(options.clone()).await.is_err());
        let mut other = PiRuntime::new();
        assert!(other.start(options.clone()).await.is_err());
        let client = runtime.client().unwrap().clone();
        assert!(!client.get_state().await.unwrap().is_streaming);
        client.get_available_models().await.unwrap();
        for command in ["switch_session", "new_session", "fork", "clone"] {
            assert!(
                client
                    .request_raw(serde_json::json!({"type": command}))
                    .await
                    .is_err()
            );
        }
        client.prompt(Prompt::new("hello")).await.unwrap();
        client.abort().await.unwrap();
        runtime.stop().await.unwrap();
        assert_eq!(runtime.state(), RuntimeState::Stopped);
        assert!(client.get_state().await.is_err());
        let types = consumer.await.unwrap();
        assert_eq!(types, ["agent_start", "message_update", "agent_end"]);
        assert!(
            fs::read_to_string(dir.path().join("args"))
                .unwrap()
                .contains("--no-session")
        );
        runtime.stop().await.unwrap();
        let stream = other.start(options.clone()).await.unwrap();
        drop(stream);
        let _ = other.stop().await;
        let mut invalid = options.clone();
        invalid.args.push("--session=on-disk.jsonl".into());
        assert!(runtime.start(invalid).await.is_err());
        let missing = LaunchOptions::new("/not-a-pi-executable", dir.path());
        assert!(runtime.start(missing).await.is_err());
        assert_eq!(runtime.state(), RuntimeState::Failed);
        let mut silent = options.clone();
        silent.args.clear();
        let dead = dir.path().join("dead-pi");
        fs::write(&dead, "#!/bin/sh\nexit 9\n").unwrap();
        fs::set_permissions(&dead, fs::Permissions::from_mode(0o700)).unwrap();
        silent.executable = dead;
        let _stream = runtime.start(silent).await.unwrap();
        assert!(runtime.client().unwrap().ready().await.is_err());
        assert_eq!(runtime.state(), RuntimeState::Failed);
        assert!(runtime.stop().await.is_err());
        let hanging = dir.path().join("hanging-pi");
        fs::write(&hanging, "#!/bin/sh\nsleep 30\n").unwrap();
        fs::set_permissions(&hanging, fs::Permissions::from_mode(0o700)).unwrap();
        let mut hanging_options = options.clone();
        hanging_options.executable = hanging;
        hanging_options.startup_timeout = Duration::from_millis(30);
        let _stream = runtime.start(hanging_options).await.unwrap();
        assert!(runtime.client().unwrap().ready().await.is_err());
        assert!(runtime.stop().await.is_err());

        let mut dropped = PiRuntime::new();
        let stream = dropped.start(options.clone()).await.unwrap();
        let remaining_client = dropped.client().unwrap().clone();
        remaining_client.ready().await.unwrap();
        let consumer = tokio::spawn(async move {
            let mut stream = stream;
            while stream.recv().await.is_some() {}
        });
        drop(dropped);
        remaining_client.close().await;
        consumer.await.unwrap();
        let stream = runtime.start(options).await.unwrap();
        drop(stream);
        let _ = runtime.stop().await;
    })
    .await
    .expect("lifecycle test exceeded deadline");
}

/// Real Pi, isolated HOME/config; no credentials, extensions or model requests.
#[tokio::test]
#[ignore = "requires installed Pi CLI; no model inference"]
async fn installed_pi_memory_state_models_abort_and_no_session_file() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir().unwrap();
        let mut options = LaunchOptions::new("pi", dir.path());
        options.clear_env = true;
        options.env = vec![
            ("PATH".into(), std::env::var_os("PATH").unwrap()),
            ("HOME".into(), dir.path().into()),
            (
                "PI_CODING_AGENT_DIR".into(),
                dir.path().join("agent").into(),
            ),
        ];
        options.args = [
            "--offline",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-themes",
        ]
        .map(Into::into)
        .into();
        let mut runtime = PiRuntime::new();
        let mut events = runtime.start(options).await.unwrap();
        let consumer = tokio::spawn(async move { while events.recv().await.is_some() {} });
        let client = runtime.client().unwrap();
        let state = client.ready().await.unwrap();
        assert!(state.session_file.is_none());
        assert!(client.get_state().await.unwrap().session_file.is_none());
        client.get_available_models().await.unwrap();
        client.abort().await.unwrap();
        runtime.stop().await.unwrap();
        consumer.await.unwrap();
        fn check(path: &std::path::Path) {
            for item in fs::read_dir(path).unwrap() {
                let path = item.unwrap().path();
                if path.is_dir() {
                    check(&path);
                } else {
                    assert_ne!(
                        path.extension().and_then(|s| s.to_str()),
                        Some("jsonl"),
                        "unexpected session file: {}",
                        path.display()
                    );
                }
            }
        }
        check(dir.path());
    })
    .await
    .expect("live Pi exceeded deadline");
}
