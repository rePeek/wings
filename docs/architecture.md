# Wings architecture

Wings is one Rust 2024 package and one window: a quiet ACP client for reading
and continuing agent conversations. The external Goose process owns the agent
loop, providers, tools, context and session persistence; Wings owns the window,
its interaction state and the presentation of the conversation. GPUI Kit 0.12
supplies the UI, the official ACP SDK 2.2.0 supplies the protocol. No Rig, Bevy
ECS, web runtime or custom runtime layer is involved.

## Layers

| Layer | Owns | Must not own |
| --- | --- | --- |
| `general/acp.rs` | Agent communication | UI, transcripts, dialogs |
| `general/session/` | Sessions, transcripts, turn state | Chat-specific behavior |
| `general/` | Providers, permissions, config, keys, theme | Chat or other business logic |
| `chat/` | Which session to show, the first prompt, drafts | ACP calls, layout |
| `screen/` | Drawing, user input | Connections, session lifecycle |

- `src/general/acp.rs`: everything ACP. The SDK connection, the Goose launch
  configuration (`goose acp`, `GOOSE_PATH_ROOT`), Goose's `_goose/unstable/*`
  provider extensions and the permission reply channel. It exposes one cloneable
  `Backend` handle, `BackendEvent`s, and the provider and device-code types the
  rest of the app uses.
- `src/general/session/mod.rs`: `Sessions`, the collection Wings currently has
  loaded plus the create/load requests Goose has not answered. A `Session` entity
  is created only once Goose reports an id, so a session's id is not optional;
  history streamed during a load is buffered here and committed only if the load
  succeeds. A create answer is matched by the request that asked for it, so a late
  reply cannot open a session nobody wanted. Which session is on screen is not
  decided here.
- `src/general/session/session.rs`: one confirmed session. It owns the id, the
  transcript, the turn state, the error line and the agent's session config
  options. A prompt allocates a turn id and a late result for a replaced turn is
  ignored. It knows nothing about chats, drafts or scrolling.
- `src/general/session/conversation.rs`: the transcript. `Conversation` merges
  streamed `SessionUpdate` chunks into `Message`s made of content blocks, so one
  answer is one message however its prose, reasoning and tool calls interleave.
  It hands the screen an `Rc`, so nothing is copied until something changes.
- `src/general/provider.rs`: `Providers`, the model catalog, defaults, sign-in
  and API-key flows. Goose persists them; Wings only tracks what it has read.
- `src/general/permission.rs`: the approval queue. One request is on screen, the
  rest wait, and the ACP payload is its own identity: answering uses the session
  id, tool-call id and reply channel the agent asked with.
- `src/general/config.rs`: Wings' own settings, appearance only. Goose keeps
  providers, models, credentials and history. The file lives in the platform data
  directory (`WINGS_DATA_DIR` overrides it), and an unreadable file falls back to
  defaults instead of failing startup.
- `src/general/keys.rs`, `src/general/theme.rs`: action definitions and
  bindings; starting typography and light/dark switching.
- `src/chat/mod.rs`: `Chat`, the chat business object. It holds the `Entity` of
  the session it is showing, the prompt buffered until a session exists, and the
  draft effects its screen applies. It owns no transcript and no ACP lifecycle.
- `src/screen/`: `main.rs` (`MainScreen`: window, overlays, backend events,
  shutdown), `chat.rs` (`ChatScreen`: virtualized transcript plus composer),
  `message.rs` (`MessageView`, which folds each block on its own), `permission.rs`,
  `picker.rs` (`SessionPicker`: stored sessions and New session) and `settings/`
  (`SettingsScreen` with its Models and Appearance pages).

`screen` does not speak ACP; `general/` imports neither `chat` nor `screen`;
`chat` selects a session from `Sessions` and never draws. `MainScreen` is the only
coordinator and the single consumer of `BackendEvent`s: it hands providers,
sessions and permissions to the entities that own them.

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

Three floating surfaces exist: the permission dialog, Settings and the session
picker. All are built on the framework dialog layer, so they trap focus, dismiss
with `Escape` and restore focus. Permission options are whatever the agent
offered, and the picker lists whatever sessions Goose reports.

Keys: `Ctrl+N` new session, `Ctrl+P` session picker, `Ctrl+,` settings (`Cmd+,` on
macOS), `Enter` send, `Shift+Enter` newline, `Escape` dismiss the topmost overlay
or cancel a running turn. Dismissing an overlay never cancels the turn.

Starting typography is applied once at startup: 16px prose, 14px interface text
and code, 8px radii, following the system light/dark mode. Appearance settings
change mode and prose size, and are remembered for the next run.

## State

`SessionState` is the single connection/turn state: `Idle`, `Disconnected`,
`CreatingSession`, `LoadingSession`, `Prompting`. Wings opens in `Idle` with no
agent running; the first message moves to `CreatingSession`. A `Session` stores
only `Idle`, `Prompting` or `Disconnected`; the two "not created yet" states are
reported by `Sessions`, because no session entity exists while Goose is still
creating or loading one.

Screens hold only their own UI state (draft, scroll, fold, expanded provider)
and act through the business objects they observe: `ChatScreen` observes
`Chat`, `ModelsScreen` reads `Providers`. `MainScreen` alone answers the agent,
applies draft effects and closes overlays.

Loads buffer their history: notifications for a session that is still loading
are collected by `Sessions` and committed to a new `Session` entity when
`session/load` succeeds. On failure the previous session and transcript stay
intact and an error is shown.

Permissions live in their own queue. `Sessions` accepts a request only for a
session it still has loaded and declines the rest; the queue shows one at a time,
and closing, cancelling a turn or losing the connection answers the rest as
`Cancelled`.

## Transport and lifecycle

Wings starts the agent on demand: the first message (or session operation) makes
`AcpAgent` launch `goose acp` and speak ACP over the child's stdin/stdout pipes.
Until then no process exists. The SDK owns launch, pipes, stderr capture and exit
cleanup, so Wings has no transport, process manager or credentials of its own;
there is no server, port or secret key.

One background thread runs one Tokio runtime and the ACP client; two channels
(`Command` inward, `BackendEvent` outward) plus a `closed` signal connect it to
the GPUI thread, so the UI never awaits the agent. A single `Backend` handle is
cloned to every owner, so more than one session or provider view still shares one
Goose process. A failed command (a rejected load, an unsupported capability, a `session/new` the
agent cannot satisfy) is reported as a `BackendEvent::Session` failure and keeps
the connection alive; only a transport failure ends the runtime and reports a
`ConnectionEvent`.

Quitting asks the agent to cancel a running turn, sends `Disconnect`, and caps
the runtime shutdown at two seconds, so a lingering task cannot hang the window;
the child process is cleaned up with the connection.

The agent path is one function in `general/acp.rs`, which a packaged build points
at the bundled binary.

## Deliberately absent

Workspace management, conversation tree, branches, agent pool, multiple concurrent
turns, PTY/SSH, PDF/Markdown/Perf viewers, plugin system, command palette, JSON
layout, custom runtime and configurable keybindings. Each one waits until the single-viewer experience is
stable.

See [agent.md](agent.md) for startup, limitations and validation.
