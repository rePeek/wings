# The agent

Wings talks to a local agent over **ACP stdio**: it spawns `goose acp` as a
child process and speaks JSON-RPC through its stdin/stdout pipes. The SDK owns
the process (launch, pipes, stderr capture, exit cleanup); Wings implements no
transport of its own.

```sh
nix develop
just agent-version      # 1.60.2 in the current flake.lock
just agent-configure    # once: choose provider and model
just run
```

No server, port, or secret key is involved. Wings needs the `goose` binary on
`PATH` — the devShell provides it. A packaged build will point `AcpAgent` at the
bundled binary instead (see `agent()` in `src/client.rs`).

## Starting Wings

Wings needs a desktop session. It requires the GUI platform, and nothing else:
the window opens even when the agent is missing or misconfigured, showing the
state in the centre of an empty transcript and the reason above the composer.

If Goose has no provider configured, `session/new` fails with
`GOOSE_PROVIDER` (or the equivalent message) and Wings reports it. The
connection stays open: run `just agent-configure` in another terminal and press
`Ctrl+N` to create a session, without restarting Wings.

## Implemented baseline

Initialize, new session, prompt, cancel, text/reasoning chunks, tool cards,
permission approval/decline through a dialog, session list through `session/list`
(if advertised) and load by session ID. Prompt execution does not block
receiving Cancel or permission choices; a rejected command reports an error
without dropping the connection.

Shutdown asks the agent to cancel a running turn, disconnects, and caps the wait
at two seconds so a lingering task cannot hang the window; the child process is
then cleaned up with the connection.

Not implemented: settings screen, config-option/model selection, multiple
simultaneous sessions, recent-session persistence, reconnect, and choosing a
different agent. Restart Wings to reconnect. Disconnection preserves rendered
history and reports unknown turn status; it never automatically replays a
prompt. Tool content rendering covers raw input/output, and non-text blocks use
a diagnostic representation.

## Validation

`just fmt-check`, `just check`, `just lint`, `just test` do not spawn an agent
and do not call a model. UI integration tests cover composer submission,
busy-turn input preservation, Stop cancellation, permission option/cancel
answers, declining a permission for another session or the wrong session, queued
permissions answered one at a time, picker listing and pointer/keyboard load,
failed versus successful history loads, dismissing an overlay without cancelling
the turn, retained transcript row identity, and tail following that pauses while
the reader is scrolled up.

These spawn the real `goose acp` binary and are ignored by default:

```sh
cargo test goose_ -- --ignored --nocapture            # initialize, session/list
cargo test start_reports_state -- --ignored --nocapture  # full client lifecycle
```

The lifecycle test also covers the unconfigured-provider path and asserts the
connection survives it. A missing agent binary is covered by an ordinary test
that requires no agent.

Still needing manual validation: end-to-end prompt/streaming with a configured
provider, permission interoperability, cancel during a live turn, and agent
crash mid-turn.
