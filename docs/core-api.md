# Core API (T018 geometry/detail development draft)

The workspace Rust API is version 0.2.0. T018 extends the existing bounded
document and native-project foundation with CPU photography, geometry and detail
evaluation. The C5 additions remain a Developer draft pending
independent numerical and integration verification.

`DocumentState::new` validates a canvas, ordered layer tree, selection, profiles,
metadata and source references against an immutable `SourceStore`.
`DocumentState::from_source` constructs an initial raster document. State fields
are private; use `Document::apply(expected_revision, command)` for edits. Retain
`DocumentSnapshot` for worker use. Its private seal authenticates the public
document/revision/state/source stamps. State IDs use versioned SHA-256 over canonical
serialized state; revisions are session stamps and advance through undo/redo.

```rust,ignore
let layer = imported.initial.roots()[0];
let mut document = Document::new(
    imported.initial, imported.sources, HistoryLimits::default(),
)?;
document.apply(document.revision(), EditCommand::SetOperation {
    layer, at: 0,
    operation: Operation::new(OperationKind::Exposure { ev: 1.0 })?,
})?;
let snapshot = document.snapshot();
```

`begin`/`update` expose transient previews. A successful `commit` creates one
history entry; `abort` retains the committed state and revision. Failed candidate
validation retains the committed page. Named snapshot addition/removal is
undoable. `document_dirty` compares saved image state and `project_dirty` compares
the current document, retained history and named snapshot index.

`Document::capture_project()` is the fallible immutable committed-project
boundary. `ProjectSnapshot` shares the current state, archived history entries,
source registries and blob leases. It excludes transaction previews and unused
staged sources and does not
load archived state pages or copy pixels. It preserves document ID, revision,
generation, retained history IDs/labels/times, cursor, before/after named indexes
and stable named IDs/labels/roots. Capturing a project can fail resource admission.

Formats can stream `serde_json::to_writer(writer, &capture)` into its own bounded
index writer; `ProjectSnapshot: Serialize` emits the typed `ProjectIndex` shape.
`capture.current_page()`, `capture.history()` and their borrowed page/root
accessors expose the same representation without private-field access.
`capture.roots()` visits current, before/after and every page's named roots.
Duplicates are intentional. For each root:

```rust,ignore
for root in capture.roots() {
    // Stream canonical authoritative state-page bytes, not re-created state.
    let state_page = capture.blobs().open(root.blob())?;
    for hash in root.blob_roots() {
        let profile_original_overlay_or_page = capture.blobs().open(*hash)?;
    }
    for source in root.sources().records() {
        // SourceRecord: Serialize; stream the record and every authoritative root.
        for hash in source.blob_roots() {
            let original_profile_or_tile = capture.blobs().open(hash)?;
        }
    }
}
```

The formats writer owns archive paths, bounded parsing, deduplication, ZIP and
migration. Retain the capture until the completed write and acknowledgement.
Do not rebuild a second document model or eagerly assemble frames for saving.

For reconstruction, parse a bounded `ProjectIndex` in formats, admit all supplied
records with `SourceStore::new(records, blobs)`, then call
`Document::from_project(index, Arc::new(sources))`. This preserves identity and
later undo/redo, unlike `Document::new`. Before publication it verifies the index
checksum, valid identities, limits, revision/generation relationship, history ID
uniqueness, cursor/chain consistency, generation parity and the minimum
transitions required by the undo cursor, named identity consistency, every retained
source's authoritative bytes, canonical state pages and recomputed state/project
hashes. Missing disk bytes reject reconstruction even when an earlier registry
admission succeeded. The restored saved project begins clean.

`ProjectIndex.index_hash` uses domain `project-index-v1` over canonical index
fields excluding `index_hash`; it additionally binds document identity,
revision/generation, limits and root descriptors. It is an integrity checksum,
not a signature. `computed_index_hash_in(resources)` supports typed index
construction by formats and independent test vectors.

History commits record `committed_at_ms: u64`, UTC Unix epoch milliseconds,
inclusive range `0..=253402300799999` (through year 9999). Core records the time
at commit and preserves it through capture/reconstruction. The pre-release
`project-roots-v1` history tuple is now
`(HistoryId, label, committed_at_ms, before, after)`. This required timestamp
addition changes hashes for nonempty history. Existing state and empty-history
project vectors are unchanged. The independent fixed timestamp vector is in
`durable_contract::persisted_commit_time_has_an_independent_project_hash_vector`.

After a captured save actually completes, call
`document.acknowledge_saved(&capture)`. It checks document identity and captured
revision/generation and installs the captured state/project baselines. An edit
made after capture stays dirty. The coordinator owns destination and request
ordering. `mark_saved()` is only a synchronous current-state convenience; it
must not acknowledge completion of an older asynchronous save.

Sources are staged separately with `stage_frame` or validated `SourceRecord`
tile indexes. Imported originals are optional for generated sources.
`SourceStore::new` binds declarations to actual tile headers, lengths, channels
and hashes. Bounded engine/version/decode/profile provenance participates in
source identity. `SourceStore::with_source` returns a new registry; existing snapshots retain the
old immutable registry. `TilePatch` replaces content-addressed tiles after
revision/state/overlay preimage checks. Unchanged tiles are shared through blob
hashes. Source IDs include normalized tile references and provenance.

`LinearTile` allocates 256×256 samples with explicit valid dimensions and zero
padding. Its sample accessor uses the padded stride. `encode` stores only valid
samples under the exact 16-byte VLYSTILE v1 header; its identity is SHA-256 over
those bytes. A missing tile is an error. `LinearFrame` is the separate packed
codec/diagnostic/full-frame boundary. GPU row alignment remains independent of
core tile dimensions.

`LinearFrame::with_reservation(reservation)` now returns `Result<LinearFrame,
CoreError>`. It checks the retained Vec capacity, and an allocation can accept
only one immutable guard. Replacing a guard, including with a zero-byte or
different-pool guard, returns an error and releases the rejected guard. Aliases
retain the original charge until the last allocation owner drops. Owned buffers
and padded tiles likewise retain their capacity charges. State admission and
deep cloning measure nested String/Vec capacities and BTree storage rather than
estimating retained structures from JSON length; archive loading reserves a
schema-counted deserialization peak before constructing the typed state.
`LinearFrame::new` accepts a caller-owned Vec without charging it.
`OperationKind::apply` reserves its library-created output before copying and
attaches that reservation to the returned frame. Merge evaluation likewise
reserves its frame copies, operation outputs and composition temporaries.

`MemoryBlobStore::memory` bounds resident blob bytes.
`MemoryBlobStore::spill` creates a private session directory, verifies durable
spill checksums, enforces the configured spill quota and retains pinned roots.
Large originals stream directly to spill. Independent `open` readers have their
own seek positions and pin charges until close. `collect` deletes only unpinned
unreachable entries. `flush` persists resident entries; `reopen` verifies the
published spill index and blobs. Free-space preflight uses safe rustix 1.1.6.
The disk quota includes the published index and the simultaneous old/new index
publication peak. `disk_bytes()` reports retained payload plus index bytes.
`StorageError::DurabilityUnknown` means the index rename succeeded but directory
synchronization failed: referenced blobs remain intact and further mutations
require a verified reopen. Collection publishes explicit excluded-blob recovery
records with hashes, lengths and checksums. Reopen verifies live data and any
remaining listed excluded files, removes only those verified collection
leftovers and synchronizes the directory. Arbitrary unindexed files still cause
`Corrupt` rejection. Private fault
tests exercise blob write/sync/verification/rename, index write/sync/rename,
post-rename directory sync, collection unlink and collection index-rename /
directory-sync boundaries.

`Renderer::submit` returns a cancellable bounded completion job. Requests and
results carry document/revision/state/preview/view/ROI/mip/quality/colour
attribution. Interactive work has priority, one active request per document and
two globally queued visible requests. CPU evaluation stitches tiles for
premultiplied area-average mips; zero-alpha RGB is canonicalized by composition
and mip evaluation. Single-source identity and pointwise colour operations retain
archival hidden RGB; compositing/filtering results cannot depend on hidden colour.
`Renderer::render` assembles the same tile evaluator into a checked packed
frame and retains its output reservation.
Worker completion retires active-token and scheduler bookkeeping before
publishing either success or failure. Shutting down a renderer after a completed
job preserves the caller's token. Shutdown cancels active and queued work;
queued jobs receive typed `Cancelled` completions.

All eighteen operation variants validate typed parameters and algorithm
versions. CPU algorithm version 1 implements Exposure, Brightness, Contrast,
Gamma, ShadowHighlight, BlackWhite, TemperatureTint, RgbGain, HueSaturation,
Vibrance, Levels, all twelve Curves channels, CubeLut, GaussianBlur, Unsharp,
BilateralDenoise, Vignette and ordered Resample. The pointwise
operations preserve alpha and signed/extended linear Rec.2020 storage; finite
output overflow returns `NumericFailure`. All four layer kinds render, including
saved text fallback, isolated groups, ordinary/clipped adjustments, masks,
clipping stacks and all sixteen accepted blends. Artistic blends use bounded D
with the accepted source residual policy; working RGB remains signed/HDR.
Adjustments interpolate straight colour and restore original alpha at their outer
boundary. Clipping retains the base's intrinsic alpha, applying base coverage once.

`CanvasEdit::Transform { canvas, transform }` is a transient old-document to
new-document edit. `crop_rect(current, [left,top,right,bottom], aspect)`,
`flip(current, horizontal)` and `straighten(current, clockwise_degrees, inscribed)`
are fallible associated constructors. Aspect crops constrain continuously about
the center, then round edges outward once. Inscribed straighten uses the maximal
centered rectangle and rounds sizes inward; exact quarter turns reuse `Rotate`.
Canvas edits transform roots and document selection once, preserve child and
mask-local transforms, preflight all locks, and publish one undo entry. Original
sources and overlays stay immutable.

Source/operation prefixes retain the actual source rectangle, independently of
canvas size. Each ordered Resample clips to that finite prefix before the next
operation. Layer placement maps the prefix into its containing plane with fixed Lanczos3
sampling. Group planes are outward geometric envelopes of all children, including
hidden/off-canvas geometry; empty groups have canonical empty planes. Root
composition includes canvas and root extents, then crops to the document only at
the output boundary. Nested groups reconstruct once per isolation boundary. Exact lattice permutations copy archival tuples; nearly exact matrices
use reconstruction. The three saved sampling modes use per-global-pixel inverse
Jacobian widths, premultiplied compensated f64 sums, transparent geometric exterior,
and full-kernel normalization. Pole validation uses actual forward source/mask
domains and composed placements; an inverse pole outside the finite forward image
does not invalidate the document. Coordinate/support arithmetic and the complete
tap-work shape are checked against image/buffer limits before dispatch.

Detail filters clamp at prefix image edges. Gaussian uses a separable
premultiplied f64 ring of width at most 256; sigma zero is an exact identity.
Unsharp uses normalized-alpha blurred colour, a working-linear luminance
threshold, and preserved center alpha. Bilateral streams deterministic full
square support with alpha-aware colour weights. Vignette evaluates local centers
through the layer-to-document mapping and the full document dimensions.
`OperationKind::apply` treats its supplied frame as the whole document, with
identity placement, and retains its admitted output allocation.

The backend interface exposes topologically ordered `TileStage` nodes for source,
operation, `Transform { forward, sampling }`, mask source/sample, coverage,
blend, clipped colour, adjustment finish and mip evaluation. Every emitted task
has `version=3`; backends advertise `(KernelKind, 3)` after adopting these
semantics. Task2-only backends receive no task3 calls: Auto falls back to CPU;
explicit Gpu returns UnsupportedKernel. Operation algorithm versions,
native schema and state hashes remain version 1. Internal keys use
`render-stage-v3`. `StageDomain { extent, to_document }` accompanies tasks and
dependencies. Tile coordinates are unsigned offsets from the signed domain origin;
`to_document` maps actual plane coordinates, without an extra origin translation.
Only document outputs have mips. `TileTask.dependency_spans` assigns every ordered
dependency exactly once to Prefix, Backdrop, Source, Intrinsic, Adjusted or Mask.
Mask stages output one channel; all other stages output RGBA, with channel-correct
reservations. Roles, bounds, domains, channels, ordering and complete task seals
are validated before external execution. `PlanLayer` adds `source_extent` and `local_to_document`; internal
planning continues borrowing snapshot operations and overlays. `TileDependency`
binds ordered content keys, domains, coordinates, bounds, channels and halos; convolution
plans depend on neighboring tiles at the preceding operation stage. Mip nodes
bind their actual children, including odd image edges. CPU and external backends
consume these same parameters through `RenderContext::input` and its validated
`publish` sink. `execute_cpu` and `allocate_output(task, valid_samples)` construct
outputs under a session-backed partition from creation. Retaining an output
after DeviceLost, another error or generation rejection retains its session
charge. `publish` admits an unowned output once and rejects foreign-pool owners;
backends should use the construction APIs for outputs they may retain on error.
Source, spatial/pointwise operations, placement, composition and mip evaluation
execute across multiple nodes. Full and ROI requests share global tile keys;
odd-edge mips retain original-area weighting.
Rows are partitioned into explicit bounded `TileStrip`s and written directly
into the padded output; output and provider allocations remain irreducible.
Each task partition admits its complete CPU peak against both the renderer and
shared session before execution. `scratch_bytes` declares the independent,
prepaid scratch peak; `gpu_peak_bytes` accounts unique uploads, output,
readback and kernel workspace separately from `peak_bytes` on CPU.
Planning simulates topological dependency lifetimes before dispatch. External
dispatch holds the GPU peak; Auto can fall back to CPU when GPU admission fails.
Insufficient capacity returns a typed resource limit before the backend runs.
The shared executor also checks each uncached task against actual CPU session
capacity, evicting oldest cache owners as needed before dispatch. Cache retention
is bounded by both its existing entry ceiling and resource admission, including
merge authentication. Caller, result and backend owners keep their allocation
charges through eviction; useful cached tiles remain reusable when capacity fits.
Allocations split the admitted reservation, and temporary inputs return their
capacity for reuse during execution. CPU source decoding uses the same admitted
partition. Context teardown releases unused admission; retained output guards
keep only their actual allocation charge through their last owner, including
errors, cancellation and stale generations. Output validation and device-loss
CPU fallback use the same ownership rules. Requests carry an
immutable `Arc<ColourPipeline>`; `ColourPipeline::working()` selects the
headless linear Rec.2020 reference. Core remains
independent of GTK, wgpu and codecs. No native file writer or legacy migration
pipeline is introduced here.

`PreparedMerge::new_cancel(snapshot, layers, source, cancel)` authenticates
full-quality bytes through the same planner and CPU executor, without a renderer
worker or second numerical loop. `PreparedMerge::new` delegates with a default
token. Authentication retains document/revision/source binding and publishes no
history mutation on cancellation or mismatched pixels. Native preview consumers
now render all supported operations, blends and layer kinds. Unsupported operation
versions retain explicit unavailable status; supported numeric/resource/storage
failures remain errors.
Source decode and prepared-kernel scratch also use prepaid task partitions
bounded by the renderer and session scratch pools. A scratch-peak preflight
checks the plan before backend dispatch. CPU execution consumes that admitted
capacity without charging it twice, and context teardown releases it.
Internal DAG planning and merge evaluation borrow operation vectors from the
immutable snapshot; the shared Curves/LUT task carrier makes its single deep
copy only after CPU admission.

`ColourPipeline::spec()` returns `&OwnedColourTransformSpec`. Its
`ColourProfile` fields expose borrowed bytes and cloning them retains their
sealed allocation charges after all pipelines drop. `ColourTransformSpec`
remains the caller-owned native transform request. LUT storage retains its
original Vec behind an Arc, avoiding a Vec-to-Arc-slice copy and charging spare
capacity. Public import propagates its cancellation token through TIFF, EXR,
RAW and HEIF decode-permit waits. Explicit low-level noncancellable convenience
APIs remain; cancellable low-level variants are `decode_tiff16_cancel`,
`raw::develop_rgb16_cancel`, `raw::develop_cancel` and `heif::decode_cancel`.

Canonical serialization counts its output before reserving the serialization
peak. Its `OwnedBuffer` result retains a CPU charge; native TIFF/RAW/HEIF/ICC
results likewise expose borrowed slices while owning their charges. Immutable
state allocations retain their charge even when an `Arc<DocumentState>` outlives
the document. Deep copying uses fallible `DocumentState::try_clone_in`.
Synchronous decoder calls acquire the session's shared decode permits.
Native scratch figures are conservative estimates, not measured process RSS.
`TileOverlay::hash_in(resources)` is the fallible session-budget variant of
`hash()`. Rendering uses it with the snapshot's resources, preserving the same
`tile-overlay-v1` canonical bytes and digest without depending on the unrelated
default scratch pool. Insufficient session capacity returns a typed error.
Importers bind the actual embedded or declared decode-space ICC profile, upright
stored orientation, decode settings and warnings into source identity. Generated
standard-space profile timestamps are fixed; embedded profiles remain verbatim.

T015 CPU pointwise details: perceptual tools use an unclipped signed sRGB
transfer after linear Rec.2020→Rec.709, with inverse conversion on return.
CPU matrices are constructed from the D65 primary coordinates in f64 and the
pointwise intermediates remain f64 until storage. Temperature/tint uses the
specified Planckian locus, CIE 1960 uv normal and Bradford adaptation relative
to the recorded baseline. Equal current/baseline controls bypass the matrix
exactly. Invalid tinted xy is rejected during parameter validation.

Curve slopes use endpoint secants and arithmetic interior secant means;
reversals and flat intervals have zero slopes. A deterministic left-to-right
Fritsch–Carlson pass limits each normalized slope pair to radius 3. Hermite
interpolation uses those slopes and both endpoint tangents extrapolate.
Within each scope, master D luma adds its delta equally to RGB, then the RGB
curves run. The complete shadow/highlight scope result is interpolated against
that scope's input, once, with weights fixed from the original pre-curves linear
Y. Scopes run global→shadow→highlight. Twelve prepared splines have a bounded
32 KiB scratch admission. Interpolation returns its exact input/result endpoint
at weight 0/1, preserving small finite results even after very large HDR input.

`CubeLut` normalizes the declared domain using per-channel min/max, evaluates
the optional per-channel 1D shaper, then evaluates the 3D table. Red varies
fastest in table storage: `(blue * edge + green) * edge + red`. Coordinates
outside [0,1] retain their fractional distance from the nearest boundary cell,
so both 1D and tetrahedral 3D stages extrapolate without output clipping.
Stable descending fractional-coordinate order fixes tetrahedral ties.
Compensated f64 accumulation retains small affine offsets when extrapolation
adds large cancelling tetrahedral increments.
`ExtendedDisplay` enters/leaves D around the full shaper/LUT chain;
`LinearWorking` stays in linear Rec.2020. This is separate from the bounded
65³ ICC `ColourPipeline`.

The existing `TileStage::Operation(OperationKind)` remains available for scalar
parameters. Plans use `TileStage::SharedOperation(Arc<SharedOperation>)` for
Curves/LUT; `owner.kind()` exposes the same borrowed typed parameters. All tiles
and backend task clones share one immutable allocation and its CPU reservation,
which survives dropping the plan. The serialized shared stage includes the
complete operation, so parameter changes still invalidate cache keys. New
backend implementations must handle this stage or explicitly refuse its
kernel; a `Colour`/`Lut` capability does not imply GPU implementation of these
operations. Geometry/detail/compositor work remains explicitly unsupported.

## Prepared merge, flatten and rasterize-copy

Use `PreparedMerge::required_range(&snapshot, &requested)` to discover the complete
consecutive sibling range. Requests must close clipping stacks. A visible outer
adjustment or non-Normal base requires the sibling prefix through the requested
end; the helper returns that explicit expansion. Preparation rejects omitted
backdrop closure rather than silently deleting lower siblings.

Resolve `MergeRange { parent, first, count }` against `snapshot.state.roots()` or
the parent's Group children, then call
`PreparedMerge::bake(&snapshot, effective_ids, BakeAction::Merge, &cancel)` and
`document.apply_bake(prepared, &cancel)`. Flatten passes all roots, including
hidden entries for removal; only visible pixels render. Rasterize-copy uses
`BakeAction::RasterCopy`: it reads locked originals, keeps them editable and
inserts a hidden raster immediately above the effective range. Insertion checks
parent/ancestor locks. Merge checks all removed descendants and ancestors.

`range()`, `extent()`, `source_record()` and `raster_copy_layer()` expose sealed
metadata. The full signed parent extent is baked, retaining off-canvas pixels;
the origin-zero source is placed at the extent's signed origin. Ancestor effects
remain outside child baking. The copy getter returns the same retained LayerId
and hidden specification on repeated calls. Its plain Layer clone is for
inspection; `apply_bake` supplies the captured document/revision/action guard.

Baking stages tiles through the same Full-quality working CPU tasks used by
rendering and caller-supplied source authentication. It allocates no full-plane
pixel buffer. Per-tile pins bridge staging to authoritative source admission;
the prepared owner retains an aggregate lease. Core-generated output needs no
second render. Existing `new/new_cancel` still authenticate every supplied tile
hash from an admitted source, now with the same closed range and full parent
extent. An empty containing plane returns `InvalidParameter("empty bake domain")`.

`apply_bake` consumes the sole preparation, admits its source into an unpublished
candidate, validates the existing command/root path and publishes one history
entry. Generic Merge also admits that sealed candidate source. Cancellation,
locks, stale state, resource/storage errors and failed publication preserve the
live source registry, roots, revision, history and dirty state. Undo/redo retains
original trees and source leases. A stale preparation must be recreated from a
fresh snapshot. No preview/display/selection conversion participates in baking.
