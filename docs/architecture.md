# Wings architecture

Wings is one Rust 2024 package. GPUI Kit 0.12 owns the UI; an external Goose
1.60.2 process owns model providers, execution, tools and session persistence.
No Rig or Bevy ECS remains in the dependency graph. Existing Rig session data is
not read, migrated or deleted.

## Modules

- `src/main.rs`: GPUI bootstrap, one window.
- `src/app.rs` (`WingsApp`): application state, lifecycle and screen
  coordination. It owns the current session, connection/readiness, the
  permission queue and the list of opened overlays.
- `src/client.rs`: every ACP-specific concern: SDK imports, request
  construction, transport/authentication, notification interpretation, tool
  updates, permission answers, session list/load, stop reasons, plus the
  display model (`SessionState`, `Row`, `RowKind`, `ToolCard`). One Tokio
  runtime thread and a lossless event channel connect it to the app.
- `src/screen/`: UI organization, no SDK dependency.
  - `main.rs`: window chrome (title, status, session actions) and layout; a
    render function rather than a retained entity.
  - `chat.rs` (`ChatScreen`): virtualized transcript plus composer. Emits
    `ChatEvent::{Send, Cancel}`; never talks to the agent.
  - `message.rs` (`MessageView`): one transcript row, fold state and Markdown.
  - `dialog.rs` (`PermissionDialog`): holds the SDK permission request and
    answers it once with an offered option ID.
  - `picker.rs` (`SessionPicker`): search and selection over `session/list`.

There is no router, screen trait, screen manager or second bridge. `screen`
does not import the ACP SDK; `client` does not import `screen`. The app is the
only coordinator between them.

## State ownership

Application state (current session, busy turn, connection, permission queue,
open overlays) lives in `WingsApp`. Screen state (draft text, scroll position,
fold state, picker search) lives in the screen entity that renders it. `busy`
and `enabled` inside `ChatScreen` are copies synchronized from the app; the app
remains the single source of truth.

Incoming ACP notifications update `SessionState` and the retained transcript
entities are synchronized by stable row identity, so streaming text keeps its
row and only changed rows are remeasured. The agent never clones the transcript
to the backend on every chunk.

## Commands and events

`Command` covers application operations only: prompt, cancel, load, new, list,
disconnect; `client.rs` builds the SDK requests. A failed command (for example a
load the agent rejects) is reported as `Event::Error` and keeps the connection
alive. Transport failure ends the runtime and reports `Disconnected`.

A pending permission keeps the original SDK request and a one-shot reply. While
it is open the dialog shows the agent's options; selecting an option answers
with that option ID, closing or cancelling answers `Cancelled`. Requests for a
session that is no longer displayed are declined immediately. Queued requests
are shown one after another.

## Keyboard and overlays

`Ctrl+N` creates a session, `Ctrl+P` opens the session picker, `Escape`
dismisses the topmost overlay. A dismissed overlay never cancels a running
turn; `Escape`/Stop only cancel the turn when no overlay owns the key. Permission
and picker surfaces use the framework Dialog layer, so they trap focus, dismiss
with `Escape` and restore focus.

Not implemented yet: settings screen, multiple simultaneous sessions, recent
session persistence, configurable endpoints, reconnect, appearance settings.

See [agent.md](agent.md) for startup, limitations and validation.
