# wings-session

Pure Rust session data and append-only history. No GPUI, Pi RPC, process execution,
or dependency on wings-llm. The application owns when to save and load.

```rust
use wings_session::{Session, SessionConfig, EntryKind, Message};
use serde_json::json;

let mut session = Session::new("Example", SessionConfig::new("/project"));
let data = json!({"content": [{"type": "text", "text": "Hello"}]}).as_object().unwrap().clone();
let first = session.append(EntryKind::Message(Message::new("user", data)?))?;
session.append(EntryKind::ThinkingLevelChange("high".into()))?;
session.set_head(Some(first))?;
assert_eq!(session.history_path()?.len(), 1);
assert_eq!(session.entries().len(), 2); // Moving head never deletes history.
# Ok::<(), wings_session::Error>(())
```

## Identity and ownership

Session IDs are persisted UUIDs. Entry IDs are string identities: newly generated
IDs use UUIDs, while short imported IDs can be represented without conversion.
Names are mutable display data, not identities. The Session owns immutable Entry
records and an explicit optional head. Only metadata/config/head can be replaced.
There is no Runtime, Entity, execution state or persisted Turn abstraction.

Appending automatically parents a new record to the head. append_entry accepts
an explicit identity/parent for later import work, but the parent must already
exist. Duplicate IDs, missing parents, forward references and invalid heads are
rejected before mutation. Multiple roots are allowed (append after clearing head).
This is a topologically ordered append-only tree, not a multi-parent DAG.
Deserialization validates the same graph invariants before returning a Session.

`path_to(None)` is empty; it never means the last record. `history_path()` uses the
current head. These are raw history queries, **not executable Context projection**.
Queries currently use linear lookup; no cache/registry/manager is introduced.

Message keeps role plus an opaque JSON map. Nested signatures, tool calls,
results, usage, arbitrary content blocks and unknown roles are retained as JSON
values, not flattened into text. This is semantic JSON preservation, not byte
preservation or a guarantee of original number spellings/key order.

EntryKind currently has Message, ModelChange, ThinkingLevelChange and Opaque.
Opaque is a data-preserving container for records not yet interpreted; it does not
mean those records can be safely ignored during execution. Pi import, Compaction,
Branch Summary, Context Edit, Merge and Squash semantics are not implemented yet.
Do not use the Wings JSON encoding as a Pi wire representation.

Timestamps retain either native Unix milliseconds or imported ISO strings. They
are metadata, not ordering keys, and this stage does not validate ISO syntax.

## Configuration

SessionConfig is data only. cwd is required; relative paths are not normalized.
Model identity separates provider from model. Tools, skills and extensions use
Option<Vec<_>>: None means native defaults/discovery; Some([]) explicitly disables
that family. Translating configuration to execution parameters belongs elsewhere.

## Storage

```rust,no_run
# use wings_session::{Session, SessionConfig, storage};
# fn example() -> Result<(), wings_session::Error> {
let session = Session::new("Saved", SessionConfig::new("/project"));
storage::save("session.json", &session)?;
let restored = storage::load("session.json")?;
assert_eq!(restored, session);
# Ok(())
# }
```

Wings snapshots use schema_version=1, independent of Pi's format version. They
include session identity, name, creation time, configuration, all records, and
head (including an explicit empty head). Save writes a unique sibling file,
syncs it, atomically replaces the target, then syncs the parent directory. On Unix
the new snapshot is owner-readable/writable only (0600). Failed temporary writes
are cleaned up. A directory-sync failure after rename means durability is
uncertain even though the new snapshot may already be visible.

The parent directory must exist. This synchronous API is intended for local
storage and must not run on a UI render path. No autosave, file locking, concurrent
writer conflict resolution, database, WAL or multi-file transaction is provided.
An atomic snapshot preserves append-only logical history; it is not a physical
append-only file. Loading rejects unknown schema versions and malformed graphs.

## Verification and next boundary

`cargo test -p wings-session` covers graph operations, stable identity, lossless
structured payloads, configuration/head persistence, corruption and atomic-write
cleanup. Existing GPUI tests must continue to pass after using these types.

Pi Header provenance, native JSONL import/export, old-version migration and
Context equivalence against the pinned official oracle are subsequent work.
No real Pi session files have been imported or read by these tests.
