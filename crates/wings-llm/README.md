# wings-llm

Pure Rust execution of one Pi RPC subprocess per host application. Currently only
x86_64 Linux is supported. No GPUI, UI, Session storage, backend abstraction,
Context restoration or independent Completion API is included.

The JSONL client, protocol, executable probe and Linux process-tree cleanup are
adapted from Gupi's `pi-rpc` (MIT, Copyright (c) 2026 Sushao; see LICENSE).
The runtime replaces Gupi's GPUI global/multi-instance orchestration rather than
porting it. Linux inherits the host environment, with optional explicit snapshots.

## Lifecycle and events

```rust,no_run
use wings_llm::{PiRuntime, LaunchOptions};

# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let mut runtime = PiRuntime::new();
let mut events = runtime.start(LaunchOptions::new("pi", "/path/to/project")).await?;
// Start consuming immediately, including before readiness and while closing.
let consumer = tokio::spawn(async move {
    while let Some(event) = events.recv().await {
        println!("{:?}", event.raw());
    }
});
let client = runtime.client().unwrap();
client.ready().await?;
let state = client.get_state().await?;
let models = client.get_available_models().await?;
let _ = (state, models);
runtime.stop().await?;
consumer.await?;
# Ok(())
# }
```

`start` intentionally returns the existing EventStream instead of `()` and returns
before protocol readiness. Otherwise startup extension requests/events could fill
the bounded queue before the caller can consume them. Await `Client::ready()`
after starting the consumer. A prompt acknowledgement is not agent completion:
continue reading events through agent_end. Callers handle extension UI requests
using `Client::reply`; the library does not make UI decisions.

`RuntimeState` describes connection lifecycle, not streaming/tool execution.
`Client::get_state` supplies Pi's current agent state. Explicit stop closes even
cloned client handles. Drop requests best-effort asynchronous cleanup; use stop
and keep Tokio alive until it completes for confirmed child/process-tree cleanup.
The global slot remains held by the child owner through cleanup. A second runtime
cannot start while a process is alive or closing. Restart requires stop first.

Every launch adds `--mode rpc --no-session`. Session/mode override CLI flags are
rejected. Model, thinking, tools, skills and extensions use Pi's native CLI flags
in LaunchOptions::args. No shell command string is constructed. This is not a
sandbox: tools/extensions can write files. The inherited protocol still contains
historical session command types, but requests for switch_session, new_session,
fork and clone are rejected to keep Pi session ownership out of this library.
No load_context or complete stub is exposed until SDK/extension feasibility is verified.

## Validation

`cargo test -p wings-llm` runs the migrated client/protocol tests and Linux fixture
process tests. No model credentials or network inference are needed.
Live Pi validation is opt-in; do not equate fixture events with real model output.

Migration source: Gupi commit `ca2cd231f87e172800ba5fb1985516b05cb4e9e9`.
`gupi-pi-runtime`'s extension and macOS login-shell capture are intentionally omitted.

Live smoke test (explicit opt-in, no model inference):
```sh
cargo test -p wings-llm --test runtime installed_pi -- --ignored --nocapture
```
Validated locally with Pi 1.6.0: startup/readiness, state, available models, idle
abort, shutdown, absent session_file and no JSONL files in an isolated agent/home
directory. Prompt/streaming/busy abort currently have fixture coverage, not a
real-provider validation. Context replacement and Completion remain unimplemented.

## Native session files

`pi::session::PiSession::load(path)` parses v3 JSONL without launching Pi.
The first record is retained as the full header; entries reuse
`pi::protocol::SessionEntry`, preserving all native types and unknown fields.
Duplicate IDs, missing/forward parents, invalid envelopes and unsupported versions
are rejected; record failures report physical line numbers.

`to_session()` (borrowing) and `into_session()` (consuming) create a Wings raw
message tree using the one-way dependency on wings-session. Only `message` records
are copied, retaining complete Message payloads and reconnecting parents to the
nearest message ancestor on each branch. Head follows the final native record's
ancestry, not simply the final message in file order. Metadata-only history produces
an empty tree. A malformed message is an explicit conversion error.

Names use the latest nonempty `session_info.name` across append order, otherwise
the first user message containing text (string or text blocks). Summary whitespace
is collapsed and capped at 80 Unicode scalar values including an ellipsis.
If no text exists, the name is `Imported session`. Original messages are unchanged.
Wings does not retain the Pi Header; it remains available only in PiSession.
The adapter copies cwd and creation time but does not infer runtime configuration.

This conversion is intentionally not lossless for execution records: model changes,
custom_message, compaction, summaries and Context Edit are not projected. Keep the
PiSession separately to retain native history. No executable Context restoration or
Pi file export is implemented. Runtime/client lifecycle remains unchanged.
