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
| `agent/` | The ACP connection, the client, agents, transcripts, permissions, providers | UI, chat-specific behavior |
| `config.rs`, `keys.rs`, `theme.rs` | Settings, actions, typography | Agent or chat logic |
| `chat/` | Which agent to show, drafts | ACP calls, layout |
| `screen/` | Drawing, user input | Connections, agent lifecycle |

- `src/agent/acp.rs`: everything ACP. The SDK connection, the Goose launch
  configuration (`goose acp`, `GOOSE_PATH_ROOT`), Goose's `_goose/unstable/*`
  provider extensions and the permission reply channel. It exposes one cloneable
  `Backend` handle and `BackendEvent`s; nothing above `agent/` names a
  `RequestId`, a `TurnId` or a `BackendEvent`.
- `src/agent/model.rs`: `ModelConfig` — a provider id, a model id and an optional
  thinking effort, and nothing else. It holds no connection, entity, credential
  or execution state, so it can be cloned, stored and passed around. It is the one
  value `Providers` and `Agent` share, and neither side knows the other exists.
  `model.json` in the data directory is Wings' own answer to what a new
  conversation should run on; without one the choice belongs to Goose.
- `src/agent/client.rs`: `AgentClient`, the service the application starts once,
  independent of any window. It owns the connection, the working directory it
  gives new sessions, the agents it has created, the create/load requests Goose
  has not answered, the provider catalog and the permission queue, and it is the
  only reader of backend events. A `Session` id Goose assigns is an index into the
  agent that holds it; history streamed during a load is buffered here and
  committed only if the load succeeds. It assembles; it decides nothing about a
  model.
- `src/agent/agent.rs`: `Agent`, the object a business holds, and `AgentState`,
  the entity behind it. An agent exists before Goose has a session for it
  (`Ready`), holds the `ModelConfig` it was created with, keeps the prompt it has
  accepted but not delivered, and creates or resumes its own session when asked to
  prompt. It applies its model to a new session before the first prompt, and
  reports a model it could not apply instead of running on another one. It owns
  the transcript, the turn state, the error line and the session config options. A
  prompt allocates a turn id, and a late result for a replaced turn is ignored. It
  knows nothing about chats, drafts or scrolling.
- `src/agent/prompt.rs`: `Prompt`, what a business asks for. Content blocks are
  the ACP ones, so a viewer can send an excerpt, an image or a resource without
  Wings inventing a second multimodal format.
- `src/agent/conversation.rs`: the transcript. `Conversation` merges streamed
  `SessionUpdate` chunks into `Message`s made of content blocks, so one answer is
  one message however its prose, reasoning and tool calls interleave. It hands
  the screen an `Rc`, so nothing is copied until something changes.
- `src/agent/provider.rs`: `Providers`, the model catalog, defaults, sign-in and
  API-key flows. Goose persists them; Wings only tracks what it has read.
  `model_config()` and `default_model_config()` are the whole connection between
  this catalog and an agent: they produce a `ModelConfig`, and `Providers` stays
  unaware of how many agents exist.
- `src/agent/permission.rs`: the approval queue. One request is on screen, the
  rest wait, and the ACP payload is its own identity: answering uses the session
  id, tool-call id and reply channel the agent asked with.
- `src/config.rs`: Wings' own settings, appearance only. Goose keeps
  providers, models, credentials and history. The file lives in the platform data
  directory (`WINGS_DATA_DIR` overrides it), and an unreadable file falls back to
  defaults instead of failing startup.
- `src/keys.rs`, `src/theme.rs`: action definitions and bindings; starting
  typography and light/dark switching.
- `src/chat/mod.rs`: `Chat`, the chat business object. It holds one `Agent`, the
  `ModelConfig` the next conversation starts on, the agent a picker asked for
  while it loads, and the draft effects its screen applies. It owns no transcript
  and no ACP lifecycle.
- `src/screen/`: `main.rs` (`MainScreen`: window and overlays), `chat.rs`
  (`ChatScreen`: virtualized transcript plus composer), `message.rs`
  (`MessageView`, which folds each block on its own), `permission.rs`,
  `picker.rs` (`SessionPicker`: stored sessions and New session) and `settings/`
  (`SettingsScreen` with its Models and Appearance pages).

`screen` does not speak ACP; `agent/` imports neither `chat` nor `screen`;
`chat` holds an `Agent` and never draws. `MainScreen` decides which overlays are
open and nothing about the protocol: `AgentClient` is started by `main`, routes
every backend event to the agent, provider or permission it belongs to, and stops
the runtime when the application quits.

## Using an agent

A business takes a `ModelConfig` — from `Providers`, from `model.json`, or from a
choice the person made — and asks the client for an agent:

```rust
let config = providers.read(cx).default_model_config()?;
let agent = client.update(cx, |client, cx| client.create(config, cx));
agent.prompt(Prompt::text("hello"), cx)?;
agent.cancel(cx);
```

`Providers` and `Agent` never hold each other: a provider entry produces a
`ModelConfig`, an agent consumes one, and both use the same `Backend`. Two agents
can run on two providers and models over one connection, each with its own session
and context, and refreshing the catalog or changing a default affects neither of
them.

The agent owns the session lifecycle, so a caller does not create, resume or retry
a session, and does not know whether `session/new` or `session/load` runs
underneath. A new session is asked for with the provider in `session/new`'s
`_meta`, then the model and effort are chosen through the options Goose reports —
`provider`, `model`, `thinking_effort`, in that order — and only then does the
first prompt go out. A model that cannot be applied is reported: the prompt comes
back and later prompts are refused rather than run on another model. An effort the
agent does not offer is simply not set.

What a caller must still handle is reported as an `AgentEvent`:
`ConversationChanged` names the message that changed, `StatusChanged` reports the
new state, `TurnFinished` ends a turn, and `PromptRejected` returns the prompt
that never reached the agent together with the error, so the caller keeps
whatever the user typed. Opening a stored session takes no model: it runs on what
Goose saved with that session.
## Interface

The window holds one viewer and nothing else: no menu bar, title chrome, status
bar, footer or persistent navigation. A user turn gets a light surface; agent
answers are laid out as a document. Reasoning and tool calls stay folded until
opened. Prose is centered at a readable measure (820 px, `READING_WIDTH`), while
the container still fills the window so future viewers can use the whole width.

The composer is one surface with one action slot: it sends when idle and stops
while generating, and shows `Stopping…` with the slot disabled until the agent
confirms the turn ended.

Above the input sit the session options the agent reported — model, thinking
effort, anything else — as one control each, and nothing when the agent offers
none. A choice is never applied optimistically: the agent's answer or its update
notification replaces the list. The options come from the `session/new` and
`session/load` responses as well as later updates, so a session is not blank
until the agent says something. Transient state appears next to it — `Generating…` while a
turn runs, and failures as a short line above the input instead of a global
banner. Tail following pauses as soon as the reader scrolls up, so streaming an
answer never yanks away the passage being read; returning to the bottom resumes
following.

Three floating surfaces exist: the permission dialog, Settings and the session
picker. All are built on the framework dialog layer, so they trap focus, dismiss
with `Escape` and restore focus. Permission options are whatever the agent
offered. The picker lists the sessions Goose reports in one response and filters
them by title or id; the agent's cursor is ignored, so an agent that pages its
history would show only the first page.

Keys: `Ctrl+N` new session, `Ctrl+P` session picker, `Ctrl+,` settings (`Cmd+,` on
macOS), `Enter` send, `Shift+Enter` newline, `Escape` dismiss the topmost overlay
or cancel a running turn. Dismissing an overlay never cancels the turn. In the
picker, `Up`/`Down` move the highlight and `Enter` opens the session, where the
search field is one `Tab` away.

Starting typography is applied once at startup: 16px prose, 14px interface text
and code, 8px radii, following the system light/dark mode. Appearance settings
change mode and prose size, and are remembered for the next run.

## State

`AgentStatus` is the single connection/turn state of one agent: `Ready`,
`Creating`, `Loading`, `Idle`, `Configuring`, `Prompting`, `Cancelling`,
`Disconnected`. `Ready` is the state no earlier version had: the agent object
exists, Goose has no session for it yet, and the first prompt is what asks for
one. Wings opens with one `Ready` agent and no agent process.

Cancel is a state, not a notification: `Cancelling` blocks a second Cancel and a
second prompt, and the agent returns to `Idle` only when the agent confirms the
turn with `Finished`. A failed Cancel reports the error and treats the agent as
disconnected instead of assuming the agent stopped. A configuration change is
`Configuring` until the agent's answer arrives, and prompts wait for it.

Screens hold only their own UI state (draft, scroll, fold, expanded provider) and
act through the business objects they observe: `ChatScreen` observes `Chat`,
`ModelsScreen` reads `Providers`. `Chat` holds an `Agent`; `MainScreen` decides
which overlay is open and applies the draft effects the chat reports.

The prompt holds its own lifecycle. An agent keeps the prompt it accepted but has
not delivered, and delivers it when its session arrives. A create or load that
fails reports `PromptRejected` with the prompt, so the caller puts the text back
in the composer instead of sending it somewhere else. A prompt that was already
delivered when the connection dropped is not retried: the agent marks the result
unknown, because Goose may have run part of the turn.

The model is a value, applied before the first prompt. A new session is asked for
with the provider in `session/new`'s `_meta`; the model and thinking effort are
then chosen through the options Goose reports, one at a time, because each change
must settle before the next and before the prompt. A model that cannot be applied
is reported and later prompts are refused, so nothing runs on a model nobody asked
for; a thinking effort the agent does not offer is left alone. A resumed session
keeps the model and directory Goose stored with it.

A dropped connection keeps the session id: the next prompt loads that session
again rather than starting another one, because the agent may already have run
part of the lost turn. If the load fails the prompt comes back, and `Ctrl+N` opens
a fresh agent on purpose.

Permissions live in their own queue. `AgentClient` accepts a request only for a
session an agent still holds and declines the rest. Every request has a
`PermissionId`, so a dialog that outlived its request cannot answer the one that
replaced it. Cancelling a turn drops only that session's requests; losing the
connection drops them all.
## Transport and lifecycle

Wings starts the agent on demand: the first message (or session operation) makes
`AcpAgent` launch `goose acp` and speak ACP over the child's stdin/stdout pipes.
Until then no process exists. The SDK owns launch, pipes, stderr capture and exit
cleanup, so Wings has no transport, process manager or credentials of its own;
there is no server, port or secret key.

A listing failure comes back as a `SessionEvent::ListFailed` and is shown in the
picker: a history query failing says nothing about the connection.

One background thread runs one Tokio runtime and the ACP client; two channels
(`Command` inward, `BackendEvent` outward) plus a `closed` signal connect it to
the GPUI thread, so the UI never awaits the agent. Turns are numbered per
connection, so a rebuilt agent cannot repeat a turn id. A single `Backend` handle
is cloned to every agent, so more than one agent or provider view still shares
one Goose process. A failed command (a rejected load, an unsupported capability, a `session/new` the
agent cannot satisfy) is reported as a `BackendEvent::Session` failure and keeps
the connection alive; only a transport failure ends the runtime and reports a
`ConnectionEvent`.

Quitting asks the agent to cancel a running turn, sends `Disconnect`, and caps
the runtime shutdown at two seconds, so a lingering task cannot hang the window;
the child process is cleaned up with the connection.

`AgentClient` is created once by `main`, before any window, and stops the runtime
from an application quit observer. The agent path is one function in
`agent/acp.rs`, which a packaged build points at the bundled binary.

## Deliberately absent

Workspace management, conversation tree, branches, agent pool, multiple concurrent
turns, PTY/SSH, PDF/Markdown/Perf viewers, plugin system, command palette, JSON
layout, custom runtime and configurable keybindings. Each one waits until the single-viewer experience is
stable.

See [agent.md](agent.md) for startup, limitations and validation.
