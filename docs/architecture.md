# Wings architecture

Wings is one Rust 2024 package. GPUI Kit 0.12 owns the UI; an external Goose
1.60.2 process owns model providers, execution, tools and session persistence.
No Rig or Bevy ECS remains in the dependency graph. Existing Rig session data
is not read, migrated or deleted.

- `src/main.rs`: window bootstrap.
- `src/app.rs`, `src/view/`: composer, permission selection and retained,
  virtualized message entities.
- `src/agent/client.rs`: one Tokio runtime thread, official ACP SDK 2.2.0,
  commands, notifications, prompt completion and permission responses.
- `src/agent/session.rs`: incremental ACP updates into display rows.
- `src/agent/presentation.rs`, `endpoint.rs`: transitional presentation/channel
  interface retained to preserve GUI tests, not a replacement ACP protocol.
- `src/agent/config.rs`: endpoint and environment-variable authentication.

ACP deltas are applied in order. UI snapshots currently use an unbounded,
lossless channel; no delta is discarded with `try_send`. Full snapshot cloning
is a transitional cost, not the final optimized event interface.

Prompt requests run independently from the command loop so cancellation and
permission responses remain possible. This baseline exposes one active session
and forbids switching or starting a new session while its prompt runs.
No client filesystem or terminal capability is advertised.

See [agent.md](agent.md) for startup, limitations and validation.
