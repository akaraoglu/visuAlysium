# Native projects and recovery (T013 development draft)

The formats crate exposes `load_native`, `load_native_preview`, `save_native`,
`SaveCoordinator` and `RecoverySession`. Core remains independent of ZIP, PNG and the archive schema.
No Core source or Test Engineer acceptance expectations changed.

The merged preview is nonauthoritative convenience data. Supported captured states
receive an actual PNG. When Core explicitly reports an unimplemented operation or
one of its known unimplemented composition/extent configurations, saving records
`preview: "unavailable-v1"` with `preview_unavailable`, a typed reason, and omits
the PNG. `PreviewStatus::Unavailable(PreviewUnavailableReason)` exposes that reason
on an editable load; the retained `preview_available` boolean remains available.
Current, history, named, source and blob roots are preserved identically in both
cases. These valid unsupported current states also support durable recovery.
Cancellation, resource, storage, numeric, backend and unexpected failures return
errors and cannot trigger preview omission. `FormatError::Render` retains non-Core
renderer errors. Formats supplies no additional numerical evaluator.

## Version 1 envelope

The archive contains a first, stored `mimetype` entry with
`application/x-visualysium-project`, canonical UTF-8 `manifest.json`,
`blobs/sha256/<lowercase typed hash>` and, when available, `preview/merged.png`.
Large-file entry headers use ZIP64. ZIP32 and ZIP64 central-directory footers
are read with checked offsets; the tests include an independently constructed
actual ZIP64 footer.

The manifest has `schema: {major: 1, minor: 0}`, `save_id`,
`required_features`, `project`, `sources`, `blobs` and `preview`.
`preview: "merged-srgb8-v1"` requires a PNG and no unavailable reason.
`preview: "unavailable-v1"` requires a `preview_unavailable` object and no PNG:
either `{"kind":"UnimplementedOperation","tag":"Brightness","version":1}` or
`{"kind":"UnimplementedConfiguration","configuration":"group/adjustment kernel"}`.
The versioned status binds this reason schema; empty/oversized reasons, unknown
statuses, conflicting fields and absent reasons are rejected.
`project` is Core's sealed `ProjectSnapshot` / validated `ProjectIndex`
representation, with document identity, revision, generation, current and named
roots, history identities/labels/commit timestamps, cursor and integrity hashes.
State pages are the exact immutable canonical bytes supplied by Core.
`sources` contains only the captured roots' unique `SourceRecord`s.
Each blob descriptor records `hash`, `kind` and observed `length`.

The required features are `committed-project-v1`, `rgba-f32-rec2020` and
`typed-state-v1`. The last feature binds the current Core model: four layer kinds,
sixteen blends and eighteen versioned operation variants. Operation algorithm
versions are retained in the authoritative state pages. Unknown schema/minor,
required feature, enum or operation version rejects editable loading.

For explicit read-only viewing, call
`load_native_preview(path, &LoadOptions, &resources, &cancel)`.
It returns `NativePreview { png, width, height }`, holding validated PNG bytes and
their shared scratch reservation. The caller must explicitly choose this route;
it never returns an editable document. Envelope compatibility checks precede typed
manifest admission in `load_native`. The preview-only route parses the bounded
canonical envelope without decoding `ProjectIndex`, source records or state pages,
so unknown editable semantics do not prevent viewing a compatible embedded PNG.
It checks the same ZIP structure, limits, every entry's observed length and CRC,
and the same bounded PNG decoder. It admits no blobs to a source store. Missing,
unavailable, unknown-version or malformed previews return an explicit error;
editable state is never substituted for an image. This API validates convenience
data, not the unknown authoritative graph, and supplies no migration.

The descriptor hash is Core's actual identity: length-prefixed `original-v1`
or `state-page-v1` followed by bytes, or SHA-256 of exact VLYSTILE bytes.
It is not a replacement plain-payload checksum. Imported originals, ICC profiles,
normalized tiles, COW overlays, inert original metadata and text fallback sources
are embedded. Generated sources legitimately have no original. Font identity
fingerprints never become required font files.

The writer uses stored entries so even highly compressible originals and metadata
obey its reader's ratio rule. The SDR convenience preview comes from the captured
committed state through Core's mip evaluator, bounded to 512 pixels per side,
converted from working Rec.2020 into clipped 8-bit sRGB with straight alpha.
It does not change authoritative float samples, hidden RGB or HDR values.

Optional same-major top-level fields are retained as inert JSON in
`LoadedProject`. Use `loaded.save_options()` for a subsequent save to preserve
them; `optional_fields()` exposes a borrowed view with retained resource ownership.
Optional fields cannot replace required envelope fields.

`SaveOptions.optional_fields` is now an immutable `OptionalFields` owner.
`loaded.save_options()`, `SaveOptions::clone()`, captured `SaveRequest`s and
`RecoverySession` settings share the same JSON tree and its CPU reservation.
The final owner releases that reservation; dropping the loaded document or
replacing a settings field cannot detach the charge from another live owner.
Sharing does not duplicate strings, arrays or object nodes and needs no second
admission. Reading through indexing, `keys()` and other borrowed map methods is
unchanged.

For caller-created fields, build a `BTreeMap<String, serde_json::Value>` and set
`options.optional_fields = OptionalFields::copy_in(&fields, &resources)?`.
This fallible constructor reserves shared CPU capacity before copying the map.
It covers key/string capacities, vector capacity and conservative BTree node
storage, including nested objects. There is no mutable map or detachable
reservation in the owner. To edit loaded fields, explicitly copy the borrowed
map into caller-owned storage, modify it, and admit the replacement with
`copy_in`. Plain-map field assignment and `.optional_fields.insert(...)`
call sites must migrate to this constructor; map comparisons use
`&*options.optional_fields`. This is an in-memory API change only: the native
wire format, exact optional values and project hashes are unchanged.

## Reader limits and publication

Before constructing `ZipArchive`, the reader checks fixed ZIP/ZIP64 footers,
central count/size/arithmetic, canonical ASCII names, bounded central extra fields
and bounded local-header metadata. It reserves parser/table memory in the supplied
store's shared resources and explicitly calls zip 9.9.0
`validate_header_consistency()`. No archive path is extracted to a caller path.

Defaults are two million entries, 64 MiB manifest, 256 MiB state page and central
table, 256 MiB aggregate metadata, 16 MiB ICC profile, 4 GiB original, 16 GiB
single entry/input and 64 GiB decompressed aggregate. Entries over 1 MiB with
ratio above 1000:1 reject. Applications can lower `NativeLimits`.
Actual observed decompression length, CRC, typed hashes and tile size bounds
are enforced. State pages establish profile/metadata role limits before originals
enter the store. Temporary load leases protect admitted blobs until reconstructed
Core roots own them.

The reader verifies the full history/source/state graph and exact transitive
blob/source set before publishing a document. It eagerly validates authoritative
tiles; it has no lazy-corruption mode. On failure, no partial document is returned.
Unreferenced staging entries already admitted to a caller's store remain ordinary
unpublished, collectible blobs.

Manifest canonicalization and typed admission use conservative shared scratch
reservations; a smaller configured resource pool can reject below structural
ceilings. These are resource ceilings, not an RSS claim or measured large-project
performance guarantee.

## Durable saves and receipts

Use one coordinator per document session. A new coordinator reports `needs_save`
for an untitled/recovered session even when Core's initial image baseline is clean.
Use `SaveCoordinator::for_loaded(&loaded, path)` for an existing native project;
the loaded file's fingerprint protects changes made before the next save request.

```rust,ignore
let loaded = load_native(path, &LoadOptions::default(), &store, &cancel)?;
let options = loaded.save_options();
let mut coordinator = SaveCoordinator::for_loaded(&loaded, path)?;
let mut document = loaded.document;
let capture = document.capture_project()?;
let request = coordinator.request(&capture, path, &options)?;
let receipt = request.execute(&cancel)?;
coordinator.acknowledge(&mut document, &receipt)?;
```

Saves serialize per canonical destination. Each request captures immutable roots
and the destination preimage. An acknowledged destination retains its previous
fingerprint across requests. Direct callers may supply
`SaveOptions.expected_fingerprint` when they already know a prior preimage.

A create-new unpredictable 0600 sibling temp is written after quota/free-space
preflight and Linux `fallocate(KEEP_SIZE)` reservation. Stored output has a
conservative bounded size estimate. The file is flushed/fsynced and reopened
through the full reader with a verification-only adapter to the pinned store;
readback never re-stages a large original into the live store. Restrictive
destination owner permissions are retained. Final fingerprint checks precede
atomic same-directory rename and parent-directory fsync.

`BeforeReplace` preserves the old destination and removes the temp where possible.
`DestinationChanged` retains the structurally validated temp for explicit Save As.
An unknown post-rename outcome retains the captured receipt privately.
`inspect_unknown` classifies old/new/unknown from the actual save ID and complete
index identity. `SaveError::verified_receipt` returns a receipt only after verified
new data and durability; the normal coordinator ordering check still applies.
Cancellation before replacement keeps old data; after replacement it finishes
durability classification.

Only the newest explicitly requested receipt can update the coordinator's active
path and Core saved baseline. A later edit stays dirty. Raster export is separate.
Concurrent preimage conflicts may require explicit retry or Save As. The portable
external-writer fingerprint precheck has the race described in the accepted
architecture; distributed filesystem atomicity is not promised. Filesystems
without required allocation/sync/atomic-replacement support fail the save.

Crash orphan `.visualysium-<save_id>.tmp` files are never substituted automatically.
Explicitly loading an offered orphan uses the same complete reader validation.

## Recovery service

`RecoverySession::create` creates a private document/session tree below
`XDG_STATE_HOME/visualysium/recovery` (or the standard HOME state fallback).
Directories must be owned and 0700. `open_private` supports a known private
session path. A live OS file lock prevents two recovery writers; process exit
releases it without a stale-lock deletion protocol.

Every open requires `replay` before queueing. Queue only
`Document::capture_project()` values after committed edits. Replacing a queued
capture coalesces scheduling while its complete retained history remains included.
The caller's existing timer drives `flush_due`: two seconds idle or thirty seconds
since pending edits began. `flush` is the explicit immediate path.

Each record first publishes a complete self-contained native root file.
The journal then writes little-endian u32 length, canonical record bytes and
32-byte SHA-256, followed by file and directory sync before acknowledgement.
The record binds version, sequence, parent/result project hashes, document,
revision, generation, native save ID and summary. Recovery never needs an input
source path or an existing native destination.

Incomplete tails are ignored and truncated only after validating their prefix.
Sequence/parent/checksum corruption stops at the last valid state and disables
appending until resolved. An uncertain failed acknowledgement requires replay;
replay reconciles a record that became durable before the failure and avoids a
duplicate generation on retry.

At 100 records or five minutes, an already durable self-contained root is
checkpointed with a versioned checksum through temp/write/fsync/replace/directory-sync. Only then is the
journal truncated and known obsolete native roots removed. A session quota includes
existing recovery files and pending publication. Unpublished crash orphans are
preserved, counted against quota and require explicit recovery/discard handling.

`recovered_through` reports only replayed/acknowledged revisions.
`requires_save_as` is always true for recovered content; callers open a new
recovered tab and must not overwrite an advisory native path. A matching actual
save receipt can compact only its exact latest covered root; later pending or
durable generations prevent pruning. The durable checkpoint is retained.
There is no automatic discard or daemon.
