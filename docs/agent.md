# The agent

Wings talks to a local agent over **ACP stdio**. The agent process is started on
demand: Wings opens instantly and spawns `goose acp` the first time a message (or
a session operation) needs it. The SDK owns the process — launch, pipes, stderr
capture, exit cleanup — so Wings implements no transport of its own.

```sh
nix develop
just agent-configure    # once, if this machine has never run Goose
just run
```

No server, port or secret key. Wings needs the `goose` binary on `PATH` (the devShell provides it) and a provider
configured in Goose. A packaged build will point `AcpAgent` at the bundled binary
instead — see `agent_config()` in `src/agent/acp.rs`. Goose keeps its state in
the platform data directory; a checkout that already has `.wings/goose` keeps
using it, and `WINGS_GOOSE_ROOT` overrides both.

## What happens on first message

With no session yet, the first `Enter` asks the agent for a session and keeps the
draft. When `session/new` succeeds the agent applies its model — the provider goes
with the session request, then the model and thinking effort are chosen through
the options Goose reports — and only then is the draft sent as the first prompt.
If the agent cannot start, has no provider, or refuses the model, the error is
shown above the composer and **the draft comes back**, so nothing typed is lost.
Starting Goose or configuring a provider later only requires pressing `Enter`
again; Wings reconnects by itself.

## Choosing the model

Goose owns providers, credentials and the model list they report. Wings keeps one
file of its own, `model.json`, in the data directory (`WINGS_DATA_DIR`, otherwise
the platform data directory next to `config.json`):

```json
{ "providerId": "openai", "modelId": "gpt-5", "thinkingEffort": "high" }
```

Every field is optional. No file, an empty one, or one that names nothing means
"let Goose decide": a new conversation then starts on the provider and model
configured for Goose, and the composer shows what the session actually uses. A
model chosen in the composer carries over to the next `Ctrl+N`. A model the
session cannot apply is reported instead of being silently replaced by the
default.

## Implemented baseline

Initialize, new session, prompt, cancel, text/reasoning chunks, tool cards,
permission approval/decline through a dialog, session list through `session/list`
(if advertised), load by session ID from the picker, and the agent's per-session
config options (model, thinking effort) in the composer. Prompt execution does not block
receiving Cancel or permission choices; a rejected command reports an error
without dropping the connection.

Shutdown asks the agent to cancel a running turn, disconnects, and caps the wait
at two seconds so a lingering task cannot hang the window; the child process is
cleaned up with the connection.

The native Settings dialog opens with Ctrl+, (Cmd+, on macOS) while idle.
Appearance changes light/dark mode and font size without starting the agent, and
is remembered for the next run. Models lists Goose's providers and edits the
subscription or API-key setup and the default provider/model; a missing or partial
model setup only affects the next chat, and never changes a conversation that is
already open.

Not implemented: renaming or deleting stored sessions, searching sessions the
agent has not listed yet, multiple simultaneous sessions, and choosing a
different agent. A dropped connection keeps the session: the next message loads it
again and never replays the lost prompt, because the agent may already have run
part of it.

## Validation

`just fmt-check`, `just check`, `just lint`, `just test` never spawn an agent and
never call a model. UI integration tests cover lazy start, first-message session
creation, restoring a draft when the agent cannot start, reconnecting after a
dropped connection, composer submission, busy-turn input preservation, Stop
cancellation, permission answers and queues, failed versus successful history
loads, listing and reopening a stored session, stale turn and stale create
results, dismissing an overlay without cancelling the turn, retained message
identity and tail-follow pausing.

These spawn the real `goose acp` binary and are ignored by default:

```sh
cargo test -- --ignored --nocapture
```

The ignored tests also cover a real prompt turn, the config options the agent
reports on `session/new`, and a bounded shutdown while a request is pending. They
need `GOOSE_PROVIDER` and `GOOSE_MODEL` for the Wings Goose root; without them
they print `skipped` instead of failing.

Still needing manual validation: permission interoperability against a real
tool call, cancel during a live turn, and an agent crash mid-turn.

## The agent crate

Everything the agent does lives in `crates/wings-agent`, which has no GPUI
dependency: the ACP connection, the client actor, the agents, the provider
catalog, the permission queue and the transcript. Wings depends on it, never the
other way around, and Cargo enforces that.

The v1 public API has two service handles: `AgentClient` owns the runtime,
provider operations and session lookup; `Agent` owns turns, snapshots, session
configuration and permission decisions. Applications use domain types such as
`Content`, `Capabilities`, `ConfigOption` and `SessionPage`, not ACP schemas.
Provider updates come from `client.watch_providers()`. A permission appears on
its owning `AgentSnapshot` and is answered with `agent.resolve_permission()`.

The same crate can be used without a window:

```sh
GOOSE_PATH_ROOT=... GOOSE_PROVIDER=... GOOSE_MODEL=... \
    cargo run -p wings-agent --example chat -- "hello"
```

For an image-capable backend and model, pass `--image ./picture.png` before the
prompt. `client.capabilities().await` initializes ACP without creating a session
or sending a prompt. The capabilities are also available through
`agent.snapshot().capabilities()` and are cleared when the connection ends.
Image, audio and embedded-resource blocks are rejected before dispatch if ACP
support isn't advertised. Protocol support does not guarantee model support.

`cargo test -p wings-agent` needs no UI either. The tests that spawn the real
agent are ignored like the application's; they are run with `GOOSE_PATH_ROOT`
(and `GOOSE_PROVIDER`/`GOOSE_MODEL` for the model path), as documented above.

## What changed with the split

The agent crate keeps three things apart that used to blur together:

- **release** — no `Agent` or `Turn` handle remains, so the runtime frees the
  object, its pending requests and its permission dialogs.
- **close** — `agent.close().await` unbinds a non-busy session, resets its local
  transcript, and keeps the agent reusable. It queues `session/close` when the
  live backend supports it. Success only confirms local release.
- **delete** — removing stored history. Never done here; it is Goose's file.

A stored session has at most one agent: `client.open()` twice returns the same
one, and only one `session/load` runs for it. An agent that lost its connection
goes back to `Loading` before it reloads, so nothing looks idle while its session
is being fetched.

Use `client.list_sessions_page(SessionQuery::new())` for direct results
without subscribing. Set `cwd` to an absolute directory to filter sessions and
pass `next_cursor` unchanged with the same filter to fetch more. Listing also
remembers the directory for a later `open()`. Existing event-based listing stays
available for the GUI.

ACP startup has a 15-second deadline, including initialization. Connection
cleanup waits up to two seconds for the SDK task before aborting it. This is not
a timeout on individual turns.

The model is a transaction, verified against what the agent reports after each
step, and re-run when a disconnected agent resumes. The prompt is only sent once
the reported options match what was asked for. A rejection is retained in the
snapshot for restoring a draft even after `Resync`.

Use `agent.submit(submission).await?.result().await?` to wait for a specific
turn without subscribing. That wait yields an outcome, not per-turn output.
Retry only when appropriate: `Rejected` returns a definitely unsent submission;
`Interrupted` leaves its execution unknown. Dropping a `Turn` does not send a
cancel request.

The transcript is shared, not copied: `AgentSnapshot::messages()` hands out the
`Arc` the agent published, so a streamed chunk costs one message view update on
screen instead of a copy of the history.
