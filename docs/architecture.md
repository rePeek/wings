# Wings architecture

Wings is one Rust 2024 package: a light desktop front end for an external Goose
1.60.2 agent. The agent owns the loop, providers, tools, context and session
persistence; Wings owns one window, its interaction state and the presentation
of the conversation. GPUI Kit 0.12 supplies the UI, the official ACP SDK 2.2.0
supplies the protocol. No Rig or Bevy ECS remains; existing Rig session data is
not read, migrated or deleted.

## Layers

Three layers, plus `main.rs` as the entry point.

| Layer | Owns | Must not own |
| --- | --- | --- |
| `client.rs` | Agent communication | UI, transcripts, dialogs |
| `app.rs` | Application state, dispatch | ACP protocol code, layout |
| `screen/` | Drawing, user input | Connections, session lifecycle |

- `src/client.rs`: the whole ACP surface — SDK imports, transport and
  authentication, request construction, notification decoding, permission
  replies, session list/load, stop reasons. It exposes `AgentClient`,
  `AgentCommand`, `AgentEvent`, `PendingPermission` and nothing about rendering.
- `src/conversation.rs`: Wings' display model. `Conversation` merges streamed
  `SessionUpdate` chunks into readable `Row`s. It holds no session ID, no busy
  flag and no persistence; the agent owns the session, Wings owns the rendering
  data.
- `src/app.rs` (`WingsApp`): the control centre. One `AppState`, the current
  `SessionId`, the `Conversation`, the pending permission queue and the screen
  entities. It converts screen events into `AgentCommand`s and `AgentEvent`s into
  state.
- `src/screen/`: `main.rs` (window layout), `chat.rs` (`ChatScreen`: virtualized
  transcript plus composer), `message.rs` (`MessageView`), `picker.rs`
  (`SessionPicker`), `dialog.rs` (`PermissionDialog`), `mod.rs` (actions).

Dependency rules: `screen` does not import the ACP SDK beyond the `SessionInfo`
data the agent returns; `client` does not import `screen` or `conversation`; the
app is the only coordinator. No router, screen trait, screen manager, second
bridge or extra runtime.

## State

`AppState` is the single connection/turn state: `Connecting`, `Disconnected`,
`Idle`, `CreatingSession`, `ListingSessions`, `LoadingSession`, `Prompting`. The
window chrome and the composer's enabled/busy appearance are derived from it;
they are not independent flags.

Screens keep only their own UI state — draft text, scroll position, fold state,
search text — and report intent through GPUI events (`ChatEvent`,
`PickerEvent`, `PermissionEvent`). Only the app answers the agent, clears an
accepted draft, or closes an overlay, so a surface is never closed twice.

Loads buffer their history: notifications arriving for a session that is still
loading are collected separately and committed when `session/load` succeeds. On
failure the previous session and transcript stay intact and the error is shown.

Permissions keep the SDK request and one-shot reply in the app. Requests for a
session that is no longer displayed are declined immediately; queued requests
are shown one at a time; closing or cancelling a dialog answers `Cancelled`.

## Transport and lifecycle

One background thread runs one Tokio runtime and the ACP client; two channels
(`AgentCommand` inward, `AgentEvent` outward) plus a `closed` signal connect it
to the GPUI thread, so the UI never awaits the network. A failed command (for
example a rejected load or an unsupported capability) is reported as
`AgentEvent::Error` and keeps the connection alive; only transport failure ends
the runtime and reports `Disconnected`.

Endpoint defaults and authentication live in `client.rs`
(`WINGS_AGENT_ENDPOINT`, `GOOSE_SERVER__SECRET_KEY`). There is no configuration
file or settings screen yet.

## Keyboard

`Ctrl+N` new session, `Ctrl+P` session picker, `Escape` dismiss the topmost
overlay. Dismissing an overlay never cancels a running turn; cancelling is a
separate Stop action or `Escape` when no overlay is open.

Not implemented: settings screen, config-option/model selection, multiple
simultaneous sessions, recent-session persistence, endpoint settings, reconnect.

See [agent.md](agent.md) for startup, limitations and validation.
