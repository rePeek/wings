# Wings architecture

Wings is one Rust 2024 package. GPUI Kit 0.12 owns the UI; an external Goose
1.60.2 process owns model providers, execution, tools and session persistence.
No Rig or Bevy ECS remains in the dependency graph. Existing Rig session data
is not read, migrated or deleted.

- `src/main.rs`: window bootstrap.
- `src/app.rs`, `src/view/`: composer, permission selection and retained,
  virtualized message entities. The GPUI owner holds the active SessionState.
- `src/client.rs`: all ACP-specific code: official SDK imports, request construction,
  transport/authentication, notification interpretation, tool updates, permission
  responses and stop reasons. It owns one Tokio runtime thread and a lossless event
  channel. SDK payloads remain intact inside the client boundary; no parallel ACP
  protocol schema is introduced.
- `src/view/session.rs`: session view and plain GUI-owned display state/rows, with
  no SDK dependency in its source. ToolCard is a render-only summary.
- `src/app.rs`: UI actions and lifecycle handling, with no ACP request construction
  or protocol variant matching.

Application configuration-file loading is separate from the connection lifecycle;
there is currently no general configuration module or TOML parser.

There is no Endpoint callback wrapper, Presentation snapshot, generic question
protocol or Rig agent tree. Incoming SDK notifications update the display state
on the GPUI thread. The backend no longer clones and sends the whole transcript
on every chunk. The retained virtual list still synchronizes against display
rows and reuses row entities.

Commands only cover actual application operations: prompt text, cancel, new/load
session and disconnect. `client.rs` constructs the corresponding SDK requests.
A PendingPermission in the client retains the original SDK request and one-shot
reply channel. The UI reads its title/options and selects an opaque string ID;
the client validates that ID and builds the official response. Dropping the panel
cancels the permission request. ACP fixtures and protocol tests also live in
`client.rs`; GUI integration tests use its fixtures.

Prompt requests run independently from the command loop so cancellation remains
possible. This baseline exposes one active session and forbids switching or
starting a new session while its prompt runs. No client filesystem or terminal
capability is advertised.

See [agent.md](agent.md) for startup, limitations and validation.
