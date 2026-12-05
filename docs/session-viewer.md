# Session Viewer

The application can open Pi `.jsonl` and Wings `.json` files through **Open session…**
or `Ctrl+O`. Import runs on the background executor; cancellation leaves the current
session unchanged, and errors appear inline without replacing the current content.
The filename extension selects the adapter. Reopening a Wings snapshot with the same
session identity activates the existing open session rather than replacing it.

The viewer shows only `Session::history_path()` for the saved head, not the entire
tree. Pi import uses the existing raw-message conversion, not executable Context
projection: compression summaries and Context Edit are not applied.

## Reading

- User messages use a muted surface; assistant messages show role/model metadata.
- String and block-array text render through GPUI Kit TextView Markdown, with
  selection enabled. Standard component text-selection/copy behavior is reused.
- Thinking, tool arguments, tool results and unknown blocks use disclosures.
- Tool arguments and unknown content are shown as fenced JSON.
- Embedded PNG/JPEG/GIF/WebP blocks render through TextView's Markdown image support;
  unsupported image payloads fall back to JSON. No custom text/image engine is used.
- The virtualized MessageScroller owns transcript scrolling. Each open session keeps
  its own view, reading position and disclosure states until closed.
- Existing new/next/previous/close commands and shortcuts remain available.

There is no composer, Agent execution, automatic saving, startup recovery or history
tree navigation in this phase. Neither wings-session nor wings-llm is modified.

## Verification

`cargo test -p wings` includes headless UI integration tests for file-picker import,
cancellation/error recovery, session switching and pointer/keyboard disclosure;
plus content-adapter and long-history/current-head-path tests. State and native
interaction assertions are not pixel-level visual evidence.

An opt-in private-file smoke test renders a real imported conversation at its head,
middle and tail without copying private content into the repository:

```sh
WINGS_VIEWER_SESSION=/path/to/session.jsonl \
  cargo test -p wings real_session_viewer_smoke -- --ignored --nocapture
```

This was run against one local ~830 KB Pi conversation. Manual native-window review
of light/dark appearance, wrapping at narrow widths, zoom, clipboard selection,
image decoding and scroll ergonomics remains necessary. Run `nix develop -c cargo run`,
press `Ctrl+O`, and select a session file to perform that review.

## Scroll-state ownership

Each visited content block retains its TextViewState in the owning MessageView,
rather than relying on virtual-row keyed element state. Scrolling a row out and
back in therefore reuses parsed Markdown and selection state. Folded details are
not parsed until first expanded. Parser content changes remeasure only the owning
row; selection notifications do not invalidate row geometry. Cached text states
are released when their session view is closed.

Regression tests assert text entity identity across repeated virtual scrolling and
disclosure toggles. This establishes state reuse, not a native GPU frame-time target;
first-visit parsing/layout and very large individual messages still need profiling.
