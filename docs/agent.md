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
permission option selection/rejection, and load by session ID (if advertised).
Prompt execution does not block receiving Cancel or permission choices.

Session List, config-option/model selection, multiple simultaneous sessions,
recent-session persistence, endpoint switching and reconnect are not yet
implemented and are not exposed as placeholder operations. Restart Wings to
reconnect. Disconnection preserves rendered history and reports unknown turn
status; it never automatically replays a prompt. Tool content rendering still
needs broader coverage beyond raw input/output. Non-text blocks currently use
a diagnostic representation.

## Validation

`just fmt-check`, `just check`, `just lint`, `just test` do not call models.
GUI tests cover composer input, SDK permission selection/cancellation, busy-turn
input preservation and retained-row identity. Streaming state has a pure unit test.

For a real, authenticated Goose initialize test (no model call), start the
server and run:

```sh
cargo test goose_initialize -- --ignored --nocapture
```

This smoke test was run successfully against Goose 1.60.2. End-to-end model
prompt/cancel/load and permission interoperability still require a configured
provider and explicit manual/integration validation; initialize alone does not
prove those workflows.
