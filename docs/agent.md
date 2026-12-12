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
instead — see `agent_config()` in `src/general/acp.rs`. Goose keeps its state in
the platform data directory; a checkout that already has `.wings/goose` keeps
using it, and `WINGS_GOOSE_ROOT` overrides both.

## What happens on first message

With no session yet, the first `Enter` asks the agent for a session and keeps
the draft. When `session/new` succeeds the draft is sent as the first prompt. If
the agent cannot start or has no provider, the error is shown above the composer
and **the draft comes back**, so nothing typed is lost. Starting Goose or
configuring a provider later only requires pressing `Enter` again; Wings
reconnects by itself.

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
is remembered for the next run. Models lists Goose's providers and edits subscription or
API-key setup and the default provider/model; a missing or partial model setup
only affects the next chat.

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
