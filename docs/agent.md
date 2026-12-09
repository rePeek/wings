# External Goose

```sh
nix develop
just agent-version                  # 1.60.2 with the current flake.lock
just agent-configure                # configure provider/model in Goose
export GOOSE_SERVER__SECRET_KEY='your-local-secret'
just agent
```

In a second terminal, enter `nix develop`, export the same secret, then
`just run`. Wings never launches or bundles Goose. Goose's workspace and
permissions are governed by its own environment; omitting client filesystem
and terminal capabilities does not sandbox Goose itself.

The default endpoint is **http://127.0.0.1:3284/acp**. SDK 2.2.0's WebSocket
implementation ignores the custom HTTP client's headers, so authenticated WS
is deliberately unsupported rather than implementing a separate transport or
silently dropping authentication. HTTP uses the official SDK's HTTP/SSE
transport and an `X-Secret-Key` header. Remote deployment must use HTTPS or a
trusted encrypted tunnel; do not expose unprotected HTTP publicly.

Connection setup and transport policy live in `src/client.rs`.
`WINGS_AGENT_ENDPOINT` overrides the default endpoint; authentication reads
`GOOSE_SERVER__SECRET_KEY`. Neither value requires a configuration file.

The earlier `~/.config/wings/config.toml` connection parser has been removed;
existing files are left untouched but are no longer read. General application
configuration is a separate concern and is not implemented yet.

## Implemented baseline

Initialize, new session, prompt, cancel, text/reasoning chunks, tool cards,
permission approval/decline through a dialog, session list through `session/list`
(if advertised) and load by session ID. Prompt execution does not block
receiving Cancel or permission choices; a rejected load reports an error without
dropping the connection.

Not implemented: settings screen, config-option/model selection, multiple
simultaneous sessions, recent-session persistence, endpoint settings and
reconnect. Restart Wings to reconnect. Disconnection preserves rendered history
and reports unknown turn status; it never automatically replays a prompt. Tool
content rendering still needs broader coverage beyond raw input/output, and
non-text blocks use a diagnostic representation.

## Validation

`just fmt-check`, `just check`, `just lint`, `just test` do not call models.
UI integration tests cover composer submission, busy-turn input preservation,
Stop cancellation, permission option/cancel answers, declining a permission for
another session or the wrong session, queued permissions answered one at a time,
picker listing and pointer/keyboard load, failed versus successful history loads,
dismissing an overlay without cancelling the turn, retained transcript row
identity, and tail following that pauses while the reader is scrolled up. Protocol-level tests
cover streaming state, permission ID mapping and transport validation.

For a real, authenticated Goose initialize test (no model call), start the
server and run:

```sh
cargo test goose_initialize -- --ignored --nocapture
```

This smoke test was run successfully against Goose 1.60.2. End-to-end model
prompt/cancel/load and permission interoperability still require a configured
provider and explicit manual/integration validation; initialize alone does not
prove those workflows.
