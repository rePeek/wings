# wings-session

Pure Rust discussion message trees and native JSON persistence. No external agent
protocol, parser, process execution or dependency on wings-llm.

```rust
use wings_session::{Session, SessionConfig, Message, storage};
use serde_json::json;
let mut session = Session::new("Example", SessionConfig::new("/project"));
let message = Message::new("user", json!({"content":"Hello"}).as_object().unwrap().clone())?;
let first = session.append(message)?;
assert_eq!(session.head(), Some(&first));
# Ok::<(), wings_session::Error>(())
```

## Model

Session owns a persistent UUID, mutable name, creation time, configuration,
immutable message entries, explicit head and optional opaque source metadata.
Source never affects history operations. Entries contain `id`, `parent_id`,
`timestamp`, and `message`; there are no execution-record types or duplicated raw
entry archives. Message retains its role and all arbitrary nested JSON fields.
Entry IDs are nonempty strings; new entries use UUIDs. Timestamp is either Unix
milliseconds or a preserved string, not an ordering key. ISO syntax is not validated.

Append parents the new message to head; explicit append supports branches and
multiple roots. Parents must precede children. Duplicate IDs, missing parents,
cycles, empty roles and invalid heads are rejected. Moving head never deletes
records. `path_to(None)` is empty, not the last entry. Deserialization validates
the entire graph. Queries currently use linear lookup.

SessionConfig is data only: cwd, directories, model, thinking_level, tools, skills,
extensions. Resource lists distinguish None (defaults/discovery) from Some([])
(disabled). Paths are not normalized. No agent execution or Context projection
is performed by this library.

## Storage

`storage::save(path, &session)` and `storage::load(path)` write/read a native JSON
snapshot containing `schema_version: 1` and a `session` object. Native JSON encoding,
decoding and atomic disk writes live in `storage.rs`. Public format dispatch belongs
to the application.
External session conversion belongs to the corresponding agent adapter.

Save validates, writes a unique sibling temporary file, syncs, atomically replaces
the target, then syncs the parent directory. Unix files are 0600. Temporary files
are cleaned up on failure; directory-sync failure after rename means durability
is uncertain even if the new file is visible. Parent directory must exist.
No autosave, locks, concurrent-writer conflict handling, database or WAL is provided.
Synchronous file I/O must not run on a UI render path.

This development schema is not frozen. Earlier experimental execution-record Entry
snapshots are not migrated; unknown schema versions are rejected. JSON preservation
means value equality, not byte identity, whitespace, key order or number spelling.

Tests cover identities, branches, empty/non-latest heads, structured message
preservation, malformed graphs, config persistence, file permissions and atomic
replacement cleanup.
