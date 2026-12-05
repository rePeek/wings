# wings-session

Pure Rust session data and append-only history. No GPUI, Pi RPC, process execution,
or dependency on wings-llm. The application owns when to save and load.

```rust
use wings_session::{Session, SessionConfig};
use serde_json::json;
let mut session = Session::new("Example", SessionConfig::new("/project"));
let data = json!({"message":{"role":"user","content":[{"type":"text","text":"Hello"}]}})
    .as_object().unwrap().clone();
let first = session.append("message", data)?;
session.append("thinking_level_change", json!({"thinkingLevel":"high"}).as_object().unwrap().clone())?;
session.set_head(Some(first))?;
assert_eq!(session.history_path()?.len(), 1);
assert_eq!(session.entries().len(), 2);
# Ok::<(), wings_session::Error>(())
```

## Session and history

Session owns its Wings UUID, mutable display name, creation time, configuration,
immutable entries, explicit head and optional original import header (`source`).
Imported session IDs remain in that header; imports allocate a new Wings UUID.
Source is data only and never participates in history operations.

Append parents a new entry to the current head. `append_entry` accepts explicit
identity and parent, which must already exist. Duplicate IDs, missing parents,
forward references, cycles and invalid heads are rejected before mutation.
Multiple roots are allowed. Moving head never deletes history.
`path_to(None)` is empty, not the last entry. Queries currently use linear lookup.
Deserialization validates the same graph invariants.

## Pi-compatible Entry schema

```json
{
  "type": "model_change",
  "id": "a",
  "parentId": null,
  "timestamp": "2026-12-05T11:00:00Z",
  "provider": "deepseek",
  "modelId": "deepseek-v4-pro"
}
```

Entry uses exactly `type`, `id`, `parentId`, `timestamp`, plus flattened business
fields. There is no `kind/data` wrapper, field translation or duplicate Entry source.
All four envelope fields are required; id/type must be nonempty. `parentId` is
explicitly null or a nonempty string. Constructors reject reserved envelope keys
in business data. Fields are private with readers; entries cannot be mutated.
Imported IDs remain unchanged; newly generated entries use UUID strings.

`kind()` reads the type string; `data()` reads the unmodified business fields.
Unknown types and fields are retained, including future Wings-specific types.
No speculative Wings extension semantics are implemented. `message()` provides
an optional typed Message view, validates its role and does not rewrite the payload.
Other business payloads are not interpreted or validated by graph operations.
Message retains role plus all nested JSON fields, signatures, tool calls, usage,
images and unknown roles. Preservation means JSON value equivalence, not byte
identity, key order, whitespace or original number spelling.

Timestamp accepts Unix milliseconds or imported strings; ISO syntax is not
validated and timestamps never determine history order. Pi imports require string
timestamps. Native Wings records currently use milliseconds.

Raw history is **not executable Context**. Pi compaction, branch summary and
Context Edit projection, as well as future Wings extensions, need separate semantics.
Merely retaining a record does not mean it is safe to ignore during execution.

## Configuration

SessionConfig is data only. cwd is required; relative paths are not normalized.
Model identity separates provider from model. Tools, skills and extensions use
Option<Vec<_>>: None means native defaults/discovery; Some([]) explicitly disables
that family. Translating configuration to execution parameters belongs elsewhere.

## Import and storage

```rust,no_run
use wings_session::{import, storage, SessionFormat};
let session = import("conversation.jsonl", SessionFormat::Pi)?;
storage::save("conversation.json", &session)?;
let restored = import("conversation.json", SessionFormat::Wings)?;
assert_eq!(restored, session);
# Ok::<(), wings_session::Error>(())
```

`format` exposes import only, dispatched through SessionFormat without plugins or
traits. Wings JSON encoding/decoding lives internally in `format/wings.rs`, Pi JSONL
parsing in `format/pi.rs`; both use the same Entry schema. Saving goes exclusively
through `storage::save()` in Wings format. `storage::load()` is the native convenience
reader. No public export API is provided.

Pi imports strictly require v3, skip blank lines and report malformed records with
1-based physical line numbers. The first record must be a header; later records
are Entries, not further headers. Unknown entry types/payloads remain uninterpreted.
Empty history is valid; otherwise initial head is the final entry. Only cwd and
creation time initialize native metadata; the original ID supplies a display name.
Runtime config/Context is not reconstructed from entry history.

Wings snapshots contain `schema_version: 1` and a `session` object including identity,
name, created_at, config, entries, explicit head and optional source header.
This development schema now uses Pi-compatible entries; earlier experimental
`kind/data/source` Entry snapshots are not migrated. Unknown Wings schema versions
are rejected. Session/Entry JSON layouts are not yet a frozen compatibility contract.

Save validates, writes a unique sibling temporary file, syncs it, atomically
replaces the target and syncs the parent directory. Unix files are 0600. Failed
temporary writes are cleaned up. A directory-sync failure after rename means
crash durability is uncertain even if the new snapshot is visible. The parent
must exist. These synchronous APIs must not run on a UI render path.
No autosave, locking, concurrent writer conflict resolution, database, WAL or
multi-file transaction is provided. Logical history is append-only; storage is
an atomically replaced snapshot, not a physically append-only file.

## Verification

Automated synthetic tests cover history, identity, atomic replacement, configuration,
explicit heads, reserved fields, malformed envelopes/graphs and exact Entry JSON
value equality across Pi → Session → Wings JSON → Session.
A local real v3 session has also been checked manually; private session files are
not committed as fixtures. Old-version migration and executable Context equivalence
against the pinned official oracle remain subsequent work.
