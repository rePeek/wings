# Wings architecture

Wings is one Rust 2024 package and one window: a quiet ACP client for reading
and continuing agent conversations. The external Goose 1.60.2 process owns the
agent loop, providers, tools, context and session persistence; Wings owns the
window, its interaction state and the presentation of the conversation. GPUI Kit
0.12 supplies the UI, the official ACP SDK 2.2.0 supplies the protocol. No Rig,
Bevy ECS, web runtime or custom runtime layer is involved.

## Layers

| Layer | Owns | Must not own |
| --- | --- | --- |
| `client.rs` | Agent communication | UI, transcripts, dialogs |
| `app.rs` | Application state, dispatch | ACP protocol code, layout |
| `screen/` | Drawing, user input | Connections, session lifecycle |

- `src/client.rs`: all ACP specifics — SDK imports, transport and authentication,
  request construction, notification decoding, permission replies, session
  list/load, stop reasons. Exposes `AgentClient`, `AgentCommand`, `AgentEvent`
  and `PendingPermission`.
- `src/conversation.rs`: the display model. `Conversation` merges streamed
  `SessionUpdate` chunks into readable `Row`s, so one answer is one row. It holds
  no session ID, busy flag or persistence.
- `src/app.rs` (`WingsApp`): the control centre. One `AppState`, the current
  `SessionId`, the `Conversation`, the permission queue and the screen entities.
  Screen events become `AgentCommand`s; `AgentEvent`s become state.
- `src/screen/`: `main.rs` (window container), `chat.rs` (`ChatScreen`:
  virtualized transcript plus composer), `message.rs` (`MessageView`),
  `picker.rs` (`SessionPicker`), `dialog.rs` (`PermissionDialog`), `mod.rs`
  (actions).

`screen` does not speak ACP; `client` does not import `screen` or
`conversation`; the app is the only coordinator. There is no router, screen
trait, screen manager, viewer registry or intermediate service layer.

## Interface

The window holds one viewer and nothing else: no menu bar, title chrome, status
bar, footer or persistent navigation. A user turn gets a light surface; agent
answers are laid out as a document. Reasoning and tool calls stay folded until
opened. Prose is centered at a readable measure (820 px, `READING_WIDTH`), while
the container still fills the window so future viewers can use the whole width.

The composer is one surface with one action slot: it sends when idle and stops
while generating. Transient state appears next to it — `Generating…` while a
turn runs, and failures as a short line above the input instead of a global
banner. Tail following pauses as soon as the reader scrolls up, so streaming an
answer never yanks away the passage being read; returning to the bottom resumes
following.

Two floating surfaces exist: the session picker and the permission dialog, both
built on the framework dialog layer, so they trap focus, dismiss with `Escape`
and restore focus. The picker filters by title or ID, moves the highlight with
`Up`/`Down`, opens the highlighted session with `Enter`, and offers a new
session. Permission options are whatever the agent offered.

Keys: `Ctrl+N` new session, `Ctrl+P` session picker, `Enter` send,
`Shift+Enter` newline, `Escape` dismiss the topmost overlay or cancel a running
turn. Dismissing an overlay never cancels the turn.

Starting typography is applied once at startup: 16px prose, 14px interface text
and code, 8px radii, following the system light/dark mode. There is no custom
theme engine; these become settings later.

## State

`AppState` is the single connection/turn state: `Idle`, `Disconnected`,
`CreatingSession`, `ListingSessions`, `LoadingSession`, `Prompting`. Wings opens in
`Idle` with no agent running; the first message moves to `CreatingSession`.
Screens hold only their own UI state (draft, scroll, fold, search) and report
intent through GPUI events (`ChatEvent`, `PickerEvent`, `PermissionEvent`); only
the app answers the agent, clears an accepted draft, or closes an overlay.

Loads buffer their history: notifications for a session that is still loading
are collected separately and committed when `session/load` succeeds. On failure
the previous session and transcript stay intact and an error is shown.

Permissions keep the SDK request and one-shot reply in the app. Requests for a
session that is no longer displayed are declined immediately, queued requests
are shown one at a time, and closing or cancelling a dialog answers `Cancelled`.

## Transport and lifecycle

Wings starts the agent on demand: the first message (or session operation) makes
`AcpAgent` launch `goose acp` and speak ACP over the child's stdin/stdout pipes.
Until then no process exists. The SDK owns launch, pipes, stderr capture and exit
cleanup, so Wings has no transport, process manager or credentials of its own;
there is no server, port or secret key.

One background thread runs one Tokio runtime and the ACP client; two channels
(`AgentCommand` inward, `AgentEvent` outward) plus a `closed` signal connect it
to the GPUI thread, so the UI never awaits the agent. A failed command (a
rejected load, an unsupported capability, a `session/new` the agent cannot
satisfy) is reported as `AgentEvent::Error` and keeps the connection alive; only
a transport failure ends the runtime and reports `Disconnected`.

Quitting asks the agent to cancel a running turn, sends `Disconnect`, and caps
the runtime shutdown at two seconds, so a lingering task cannot hang the window;
the child process is cleaned up with the connection.

The agent path is one function in `client.rs`, which a packaged build points at
the bundled binary. The theme is GPUI Kit's own; there is no custom theme engine
and no settings screen yet.

## Deliberately absent

Workspace, conversation tree, branches, agent pool, multiple concurrent turns,
PTY/SSH, PDF/Markdown/Perf viewers, plugin system, command palette, JSON layout,
configurable keybindings and settings UI. Each one waits until the single-viewer
experience is stable.

See [agent.md](agent.md) for startup, limitations and validation.
