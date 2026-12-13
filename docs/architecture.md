# Wings architecture

Wings is one Rust 2024 package and one window: a quiet ACP client for reading
and continuing agent conversations. The external Goose process owns the agent
loop, providers, tools, context and session persistence; Wings owns the window,
its interaction state and the presentation of the conversation. GPUI Kit 0.12
supplies the UI, the official ACP SDK 2.2.0 supplies the protocol. No Rig, Bevy
ECS, web runtime or custom runtime layer is involved.

## Workspace

```
wings/
├── Cargo.toml            the application
├── crates/wings-agent/   the agent capability, with no UI dependency
└── src/                  windows, chat, settings
```

`wings-agent` does not depend on GPUI, on the window, or on Wings' data
directory. The application depends on it, not the other way around. That boundary
is enforced by Cargo, so an accidental `use gpui_kit` in the agent crate is a
compile error rather than a review question.

## Layers

| Layer | Owns | Must not own |
| --- | --- | --- |
| `wings-agent` (`crates/`) | The ACP connection, the client, agents, transcripts, permissions, providers, the model value | UI, windows, an application's data directory |
| `src/follow.rs` | Waiting for the agent runtime off the window thread | Agent state |
| `src/config.rs`, `keys.rs`, `theme.rs` | Settings, actions, typography, `model.json` | Agent or chat logic |
| `src/chat/` | Which agent to show, the model a new conversation starts on, drafts | ACP calls, layout |
| `src/screen/` | Drawing, user input | Connections, agent lifecycle |

- `crates/wings-agent/src/acp.rs`: everything ACP. One live `Connection` — the
  SDK's `ConnectionTo<Agent>` plus the task that owns `goose acp` — the launch
  configuration, Goose's `_goose/unstable/*` provider extensions and the
  permission request type. The runtime sends requests through the connection
  directly; there is no second command loop between them. Nothing above this
  module names a protocol method.
- `crates/wings-agent/src/client.rs`: `AgentClient`, the service an application
  starts once, and the actor behind it. It owns one thread, one Tokio runtime and
  one command channel: the business one. The connection is opened the first time
  something needs the agent and re-opened after a drop; requests are issued from
  the actor and their results come back tagged with the agent or session they
  belong to, so the protocol's own request ids never leave the connection.
- `crates/wings-agent/src/agent.rs`: `Agent`, a cloneable handle with no state of
  its own, and `AgentState`, owned by the runtime. An agent exists before Goose
  has a session for it (`Ready`), holds the `ModelConfig` it was created with,
  keeps the prompt it has accepted but not delivered, and creates or resumes its
  own session when asked to prompt. It applies its model to a new session before
  the first prompt, and reports a model it could not apply instead of running on
  another one. Callers read `snapshot()` / `status()` and follow `subscribe()`.
- `crates/wings-agent/src/model.rs`: `ModelConfig` — a provider id, a model id and
  an optional thinking effort. It is the one value a provider and an agent share;
  where an application stores its default is that application's business.
- `crates/wings-agent/src/prompt.rs`: `Prompt`, what a business asks for. Content
  blocks are the ACP ones, so a viewer can send an excerpt, an image or a resource
  without a second multimodal format.
- `crates/wings-agent/src/transcript.rs`: the transcript, and the one type of
  it that is public — a `Message`. `Transcript` merges streamed chunks into
  messages of content blocks and hands them out as an `Arc`, so one answer is one
  message however its prose, reasoning and tool calls interleave, and reading it
  costs a refcount. It stays private: a caller reads messages, never the writer.
- `crates/wings-agent/src/provider.rs`: the model catalog, defaults, sign-in and
  API-key flows. `model_config()` and `default_model_config()` are the whole
  connection between the catalog and an agent: they produce a value, and the
  catalog stays unaware of how many agents exist.
- `crates/wings-agent/src/permission.rs`: the approval queue and its handle. One
  request is on screen, the rest wait, and answering names the request it belongs
  to so a stale dialog cannot answer a newer one.
- `src/model.rs`: reads `model.json` from Wings' data directory and turns it into
  the crate's `ModelConfig`; a missing file means Goose decides.
- `src/follow.rs`: waits on the agent runtime's channels from a background task,
  because GPUI expects its own tasks to be woken on the window thread.
- `src/config.rs`: Wings' own settings, appearance only. The file lives in the
  platform data directory (`WINGS_DATA_DIR` overrides it), and an unreadable file
  falls back to defaults instead of failing startup.
- `src/keys.rs`, `src/theme.rs`: action definitions and bindings; starting
  typography and light/dark switching.
- `src/chat/mod.rs`: `Chat`, the chat business object. It holds an `Agent`, a copy
  of its snapshot, the model a new conversation starts on, and the draft effects
  its screen applies. It owns no transcript and no session lifecycle.
- `src/screen/`: `main.rs` (`MainScreen`: window and overlays), `chat.rs`
  (`ChatScreen`: virtualized transcript plus composer), `message.rs`
  (`MessageView`, which folds each block on its own), `permission.rs`,
  `picker.rs` (`SessionPicker`: stored sessions and New session) and `settings/`
  (`SettingsScreen` with its Models and Appearance pages).

`screen` does not speak ACP, and `wings-agent` imports neither Wings nor GPUI;
`chat` holds an `Agent` and never draws. `MainScreen` decides which overlays are
open and nothing about the protocol: the client is started by `main`, routes every
backend event to the agent, provider or permission it belongs to, and stops the
runtime when the application quits.
## Using an agent

Nothing in this section touches GPUI. A program starts one client, takes a
`ModelConfig` — from the provider catalog, from `model.json`, or from a choice
the person made — and asks for an agent:

```rust
let client = AgentClient::start_with(Launch::default())?;
let model = client.providers().load_default_model().await?;
let agent = client.create(model).await?;

let turn = agent.submit(Submission::text("hello")).await?;
let outcome = turn.result().await?;
client.shutdown().await?;
```

`crates/wings-agent/examples/chat.rs` is exactly that program, and runs against a
real Goose:

```sh
GOOSE_PATH_ROOT=... GOOSE_PROVIDER=... GOOSE_MODEL=... \
    cargo run -p wings-agent --example chat -- "hello"
```

`Providers` and `Agent` never hold each other: a provider entry produces a
`ModelConfig`, an agent consumes one, and both use the same ACP connection. Two
agents can run on two providers and models over one connection, each with its own
session and context, and refreshing the catalog or changing a default affects
neither of them. `default_model_config` reads what the catalog last reported;
`load_default_model` asks Goose first when nothing has been read yet.

### One session, one agent

`client.open("session")` is the only way to show a stored session, and asking for
the same one twice returns the same agent: at most one agent exists per session,
and at most one `session/load` is in flight for it. A second caller joins the
load that is already running instead of starting another.

An agent that lost its connection goes back to `Loading` — not straight to
`session/load` — so no caller sees an idle agent whose session is being reloaded,
and a prompt waits for the session instead of being refused.

### The model is a transaction

A new session is asked for with the provider in `session/new`'s `_meta`, then the
model and effort are chosen through the options Goose reports — `provider`,
`model`, `thinking_effort`, in that order — and only then does the first prompt go
out. A step counts as applied when the agent *reports* it, not when the request
was accepted: after each `set_config_option` the reported options are compared
with what was asked for. A model that cannot be applied is reported and the prompt
comes back; later prompts are refused rather than run on a model nobody asked for.
An effort the agent does not offer is skipped and reported, not fatal.

The same transaction re-runs when a disconnected agent resumes its session, and a
resumed *stored* session takes no model at all: it runs on what Goose saved. A
choice the caller makes in the composer becomes what that agent wants from then
on, so it is verified the same way.

### What a caller reads

A caller reads `snapshot()` for the state, or awaits `watch()`. The snapshot is
published *before* the events that describe it, so a subscriber reacting to an
event already sees the state it belongs to.

`subscribe()` is the change notification: `TranscriptChanged` names the one
message that changed, `StatusChanged` reports the new state, and
`TurnFinished(TurnOutcome)` reports a terminal outcome. That stream may drop — a
subscriber that falls behind receives `AgentEvent::Resync` and re-reads the
snapshot. `rejection()` and `rejections()` support draft recovery, while
`completed_turns()` and `outcome()` describe the most recent settlement.

`submit()` returns a `Turn` when it accepts a submission. Its `result()` does not
depend on the snapshot or event stream. `Rejected` carries the original
submission and means its prompt was definitely not sent. `Interrupted` means
the execution result is unknown; callers should not retry it automatically.
`Completed(StopReason)` retains the backend's ACP reason and does not imply
business success: refusal and protocol limits are distinct from `EndTurn`.
`Cancelled` represents ACP's cancellation reason.
The snapshot is the agent's current view, not output owned by a particular turn.

### Release, close, delete

The three are kept apart. **Release** happens once no `Agent` or `Turn` handle
keeps the agent alive. The runtime frees it, drops its permission dialogs, and
forgets its session binding. **Close** via `Agent::close()` unbinds a non-busy
session and resets the local transcript without releasing the agent. Both paths
can send best-effort `session/close` to a capable live backend. **Delete** removes
stored history, which is Goose's file, not ours — the crate never does it.

The runtime lives until `shutdown()` or until the last `AgentClient` is dropped.
ACP initialization is bounded; shutdown drains already delivered responses
without sending follow-up requests, settles remaining turns, and clears permissions.
Without an execution timeout, a responsive transport with no terminal prompt
response still requires backend-confirmed cancellation, disconnect, or shutdown.
## GPUI on top

The application bridges the two without letting either into the other:

- `main` creates the one agent the window opens with, before any frame draws, and
  hands it to `MainScreen`; no screen blocks the drawing thread. Answering a
  permission goes through a spawned task, so the dialog closes immediately.
- `src/follow.rs` waits on the runtime's channels inside `cx.background_spawn`,
  because GPUI expects a window's tasks to be woken on the window thread.
- `Chat` keeps a copy of the agent snapshot and forwards transcript changes, so
  `ChatScreen` touches the one message that changed: an appended message builds
  one view, an updated one repaints and remeasures itself. A `Resync` resets the
  screen to a full read. Nothing copies the transcript per frame — `Chat` hands
  out the `Arc` the agent published.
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
act through the handles they observe: `ChatScreen` observes `Chat`, `ModelsScreen`
reads the provider snapshot, `MainScreen` shows the permission view the client
publishes. `Chat` holds an `Agent` and a copy of its snapshot; `MainScreen` decides
which overlay is open and applies the draft effects the chat reports. The agent
runtime and the window are two threads with channels between them, never shared
state.

The prompt holds its own lifecycle. An agent keeps the prompt it accepted but has
not delivered, and delivers it when its session and model are ready. A create,
load or configuration that fails puts the prompt back in the snapshot's
`rejection()`, so the caller restores the text instead of sending it somewhere
else. A prompt that was already delivered when the connection dropped is not
retried: the agent marks the result unknown, because Goose may have run part of
the turn.

The model is a transaction applied before the first prompt. A new session is asked
for with the provider in `session/new`'s `_meta`; the model and thinking effort are
then chosen through the options Goose reports, one at a time, because each change
must settle — and be *reported as applied* — before the next and before the
prompt. A model that cannot be applied is reported and later prompts are refused,
so nothing runs on a model nobody asked for; a thinking effort the agent does not
offer is skipped and reported. A resumed session keeps the model and directory
Goose stored with it; an agent that lost its connection re-applies the model it
was created on, and a stored session is resumed in the directory the listing
reported for it, not whatever directory the application happens to be in.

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
the runtime open a `Connection`, which launches `goose acp` and speaks ACP over
the child's stdin/stdout pipes. Until then no process exists. The SDK owns launch,
pipes, stderr capture and exit cleanup, so Wings has no transport, process
manager or credentials of its own; there is no server, port or secret key.

A listing failure is reported as `ClientEvent::ListFailed` and shown in the
picker: a history query failing says nothing about the connection.

One background thread runs one Tokio runtime, the connection and the actor. The
window talks to it over one command channel and reads snapshots and events; the
actor talks to the agent over the SDK's `ConnectionTo<Agent>`. Requests are
spawned, never awaited in the actor, so a permission dialog, a cancel or a second
agent keeps being served while a turn runs. Each result comes back tagged with
the agent or session it belongs to; the protocol's request ids stay inside the
connection.

Nothing waits inside an SDK handler. The permission handler forwards the request
and returns, and the wait for a person happens on a task of its own — a handler
that waited would hold up every message behind it. The same rule is why a prompt
is spawned as a request rather than awaited on the actor.

A failed request (a rejected load, an unsupported capability, a `session/new` the
agent cannot satisfy) is reported to the agent that asked for it and keeps the
connection alive; only a transport failure ends the connection, and the runtime
then marks every agent disconnected, hands back any prompt that never left, and
opens a new connection the next time something needs one.

Quitting asks the agent to cancel a running turn, stops the connection and caps
the runtime shutdown at two seconds, so a lingering task cannot hang the window;
the child process is cleaned up with the connection.

`AgentClient` is created once by `main`, before any window, and stops the runtime
from an application quit observer.
## Deliberately absent

Workspace management, conversation tree, branches, agent pool, multiple concurrent
turns, PTY/SSH, PDF/Markdown/Perf viewers, plugin system, command palette, JSON
layout, custom runtime and configurable keybindings. Each one waits until the
single-viewer experience is stable. Deleting stored sessions is deliberately not
here either: the crate releases and closes, and the history stays Goose's to
remove.

See [agent.md](agent.md) for startup, limitations and validation.

## Using the ACP SDK

The crate is a business layer over the official SDK, not a second protocol
client. Where ACP already has the type, the crate uses it:

- `SessionId` names a session everywhere — the agent's state, the `sessions` and
  `loading` indexes, the directory table, the permission queue.
- `SessionInfo` is what a listing returns, unmodified: the picker sees the same
  title, working directory and update time Goose reported.
- `SessionConfigOption` is the one configuration representation. The composer's
  shape of it (a name, the value in effect, `On`/`Off` for a boolean) is built in
  `src/chat`, where a UI belongs.
- A `ToolCall` is recorded as the agent sent it, and a `ToolCallUpdate` is merged
  into it; any other `ContentBlock` is kept whole instead of being reduced to a
  MIME type. `ToolCard` and the per-kind variants are gone.

Two SDK decisions are recorded here because they will be asked again:

**`ActiveSession` is not used.** Its `send_prompt` takes text only and keeps just
the stop reason, and its dynamic message routing sits *behind* the global
`on_receive_notification` handler this crate registers to route every session's
notifications. Adopting it would cost multimodal prompts, full `PromptResponse`s,
and the global router. `ConnectionTo` gives everything the crate needs without
those losses.

**History replay stays ours.** `RestoreSessionBuilder` installs routing and
cleans it up on failure, but it does not expose a "history finished" boundary or
a drain. Committing a transcript only when the load succeeds, and keeping history
out of the next prompt's output, needs our own buffer; the protocol routing is the
part the SDK does well, and the part that is one notification channel here.

The crate is no longer a protocol client of its own. The second command system is
gone: there is no `Backend`, no `Command` enum, no `dispatch`, no `RequestId`
table of pending creates and loads, and no `SessionEvent` vocabulary for the SDK's
replies. A connection is a `ConnectionTo<Agent>` plus the task that owns it; the
runtime sends `NewSessionRequest`, `LoadSessionRequest`, `PromptRequest`,
`SetSessionConfigOptionRequest`, `CancelNotification` and `CloseSessionRequest`
itself, and reads the typed responses. Results it cannot wait for are tagged with
the agent or session they belong to, which is the only correlation the crate
needs. The provider extension methods and the permission queue stayed, because
neither is protocol plumbing.

A transition carries events, a rejection, and **at most one** ACP request. That
invariant is what lets the actor's loop be a loop instead of a queue: publish the
state, send the one request, and what that request causes is the next transition.
The old `Vec<Action>` and its merge could express a sequence no transition ever
produced.

### Message order and connection generations

Notifications and responses travel through **one** channel per connection, and
the response side is filled by the SDK's ordered callback
(`on_receiving_result`), not by a task that awaits `block_task`. ACP orders a
turn's last chunk before the response that ends it, and the SDK lets a callback
run before it dispatches anything behind the response; two channels and a
`select!` would have thrown that order away, so a transcript could still be
missing its last chunk when `TurnFinished` arrived.

Requests are handed to the SDK **on the runtime task**, before anything the same
transition causes next, and only the wait for the answer happens elsewhere. A
`tokio::spawn` that also sent the request would make "accepted" mean "a task was
created", and a cancel could overtake the prompt it was meant to stop.

Each connection owns its channel. When a connection is replaced, its channel is
dropped, so a late outcome from the old one — a failed model change, a turn that
ended after the drop — cannot touch the agent state the new connection is
building. No request ids and no generation numbers are needed: the channel *is*
the generation.

A turn that was running when its connection went away ends as
`TurnOutcome::Interrupted` (with `completed_turns` incremented and a
`TurnFinished` event), whether the runtime notices the transport closing first or
the pending request failing with `is_incoming_transport_closed`. Nobody waits for
an answer that can no longer arrive, and `is_unknown()` says the result is
unknown rather than empty.

### What a late answer can and cannot do

An answer can arrive after the thing that asked for it is gone — a session Goose
finished making for an agent the business released, a load whose agent was
dropped, a request that failed because the connection closed. Those are handled
where the outcome is read, not by a lifecycle framework:

- a session made for an agent that no longer exists is **closed**, not indexed;
- a load is only applied to the agent that is waiting for it, and a load whose
  agent is gone is dropped;
- a failed response is `abandon`ed only for an agent that still exists.

A failed registration of the SDK's ordered response callback is reported as a
send failure instead of being ignored, so a request whose answer can never be
delivered does not look accepted.

When the transport closes, the runtime first lets the connection task finish and
then reads everything it queued. The SDK returns from a connection only once its
dispatch loop — the thing that runs the response callbacks — is done, so a turn
answered just before the pipe closed is *finished*, not interrupted. The 2.2.0
SDK closes the remaining registration window only for its own ordered requests
(`prepare_request` is not public yet); upgrading is the place to revisit that.

### One load per session, one owner per request

Closing a released session used to be delegated to a task, which could put the
`session/close` behind a later `session/load` of the same session. It is submitted
on the runtime task now and the answer is `detach`ed, like every other request the
runtime does not wait for.

A session whose history is still streaming cannot be replaced: the stream belongs
to the session, not to the agent that asked for it, and history notifications carry
no id that could tell two streams apart. A second agent asking for the same session
while a load is running becomes its *successor*: the load keeps filling the buffer
it started with, the successor starts its own load when the first one ends, and the
first one's history is discarded — `Loading` holds both `agent` (who asked, if it
still exists) and `waiting` (who goes next).

A provider flow carries a ticket. A disconnect or a newer request takes the ticket
away, so an answer that arrives afterwards is dropped instead of replacing the
catalog the new connection is building.

### Submission: input and attachments

A `Submission` separates user `input` from supporting `attachments`. Both use
ACP's `ContentBlock`. `deliver` assembles them once, input first, and sends an
ACP `PromptRequest`. Command and skill interpretation belongs to Goose, not
Wings.

A delayed rejection returns the whole submission in `SubmissionRejection`, but
the composer restores only `input_text()`, never attachment text.

The transcript records the assembled content and keeps the original submission
as `Option<Arc<Submission>>`. Chat displays local user input inline and puts
attachments in one collapsed section. History replay has `submission: None`
and displays the original content as received; it cannot reconstruct the input
and attachment split. `MessageId` is local to the reconstructed transcript and
must not be used as a durable identifier across restores.

### Available commands

For a live session, applications read ACP-native command descriptors from
`AgentSnapshot::available_commands()` and observe changes with `Agent::watch()`.
Updates replace the whole list; early updates are scoped to their create or
load, and disconnect clears the live list.

Before a session exists, `AgentClient::list_available_commands()` asks Goose
for commands in the client's working directory. This opens the connection on
demand but does not create a session. An unsupported extension returns an empty
list; other discovery errors are returned to the caller independently of chat.
