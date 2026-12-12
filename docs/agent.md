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

No server, port or secret key. Wings needs the `goose` binary on `PATH` (the
devShell provides it) and a provider configured in Goose. A packaged build will
point `AcpAgent` at the bundled binary instead — see `agent_config()` in
`src/general/acp.rs`.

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
(if advertised) and load by session ID. Prompt execution does not block
receiving Cancel or permission choices; a rejected command reports an error
without dropping the connection.

Shutdown asks the agent to cancel a running turn, disconnects, and caps the wait
at two seconds so a lingering task cannot hang the window; the child process is
cleaned up with the connection.

The native Settings dialog opens with Ctrl+, (Cmd+, on macOS) while idle.
Appearance changes light/dark mode and font size for the current run without
starting the agent. Models lists Goose's providers and edits subscription or
API-key setup and the default provider/model; a missing or partial model setup
only affects the next chat.

Not implemented: persisted appearance settings, config-option selection, multiple
simultaneous sessions, recent-session persistence, and choosing a different
agent. Disconnection preserves the transcript, clears the session, and reports
unknown turn status; the next message opens a new session and never replays the
old prompt.

## Validation

`just fmt-check`, `just check`, `just lint`, `just test` never spawn an agent and
never call a model. UI integration tests cover lazy start, first-message
session creation, restoring a draft when the agent cannot start, reconnecting
after a dropped connection, composer submission, busy-turn input preservation,
Stop cancellation, permission answers and queues, failed versus successful
history loads, dismissing an overlay without cancelling the turn, retained row
identity and tail-follow pausing.

These spawn the real `goose acp` binary and are ignored by default:

```sh
cargo test goose_ -- --ignored --nocapture               # initialize, session/list
cargo test connects_on_demand -- --ignored --nocapture    # lazy start + shutdown
```

Still needing manual validation: end-to-end prompt/streaming with a configured
provider, permission interoperability, cancel during a live turn, and an agent
crash mid-turn.
