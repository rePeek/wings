# Wings architecture

Wings is one Rust 2024 package. GPUI Kit 0.12 owns the UI; an external Goose
1.60.2 process owns model providers, execution, tools and session persistence.
No Rig or Bevy ECS remains in the dependency graph. Existing Rig session data
is not read, migrated or deleted.

- `src/main.rs`: window bootstrap.
- `src/app.rs`, `src/view/`: composer, permission selection and retained,
  virtualized message entities. The GPUI owner holds the active SessionState.
- `src/client.rs`: one Tokio runtime thread, official ACP SDK 2.2.0,
  application commands and a lossless event channel. SDK requests,
  notifications, permission requests/responses and prompt results pass through
  without a parallel protocol schema. It also owns endpoint defaults, environment
  authentication and transport validation.
- `src/view/session.rs`: session view, GUI-owned display rows and incremental
  SessionUpdate handling. ToolCard is a render-only summary, not an ACP ToolCall
  replacement.

Application configuration-file loading is separate from the connection lifecycle;
there is currently no general configuration module or TOML parser.

There is no Endpoint callback wrapper, Presentation snapshot, generic question
protocol or Rig agent tree. Incoming SDK notifications update the display state
on the GPUI thread. The backend no longer clones and sends the whole transcript
on every chunk. The retained virtual list still synchronizes against display
rows and reuses row entities.

Commands only cover actual application operations: prompt, cancel, new/load
session and disconnect. A permission panel holds the original SDK request and a
one-shot reply channel carrying the SDK response. Dropping the panel cancels
the permission request; selection uses the SDK's PermissionOptionId, not an
index into a copied choice list.

Prompt requests run independently from the command loop so cancellation remains
possible. This baseline exposes one active session and forbids switching or
starting a new session while its prompt runs. No client filesystem or terminal
capability is advertised.

See [agent.md](agent.md) for startup, limitations and validation.
