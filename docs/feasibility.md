# T005 / att-001 native bootstrap evidence

Developer draft, 2026-12-04. This records observed development evidence, not
independent integration or product acceptance.

## Implemented boundary

Four production crates are registered in Cargo.toml. Core exports validated
nonzero resource ceilings, checked image-size arithmetic and standard errors.
It does not allocate an image or claim to implement rendering. Formats owns
the entire unsafe Rust/C ABI boundary and C++ RAII bridge. GPU currently provides
Vulkan backend selection and checked RGBA8 size arithmetic; no adapter/device,
shader, compute or readback operation is claimed. Desktop provides an
AdwApplicationWindow, native header and honest bootstrap content, with a compiled
GResource stylesheet and the `visualysium` executable.

Formats' version/capability values are copied into Rust-owned values. No native
pointer appears in the public safe API. Raw, HEIF and metadata header probes
borrow a byte slice only during the call, then release the native handle before
returning. libheif's no-copy buffer remains live until context destruction.
LibRaw uses libraw_close, HEIF uses heif_context_free, GExiv2 uses g_object_unref,
GError uses g_error_free, and ICC profiles use cmsCloseProfile. GExiv2 initialization
and parsing are serialized; libheif initializes once and balances initialization
with shutdown. C++ exceptions are caught at the C ABI.

Checks reject empty input, oversized input, null pointers, lengths above native
signed-length capacity and undersized version output before copying. Native
status codes remain attached to the library identity. Input byte limits do not
bound every allocation inside native parsers. The bootstrap does not expose
untrusted file opening through the shell. Native parser isolation, full decode
budgets and malformed-file coverage remain required later.

The ICC probe creates an sRGB profile, serializes it into an owned vector, reopens
it and verifies RGB colour space. This proves linkage and an actual profile
ownership path, not float transforms, proofing or numerical colour correctness.

## Exact versions and primary references

Observed `pkg-config --modversion gtk4 libadwaita-1 libraw libheif gexiv2 lcms2`:
**4.14.5, 1.5.0, 0.21.2, 1.17.6, 0.14.2, 2.14**, respectively.
GTK runtime initialization is still unverified in this worker.

Local, version-matched registry primary sources are under:

```text
/tmp/visualysium-cargo-cache/registry/src/index.crates.io-1949cf8c6b5b557f/
  gtk4-0.9.7/Cargo.toml
  libadwaita-0.7.2/Cargo.toml
  wgpu-24.0.5/Cargo.toml
  wgpu-core-24.0.5/Cargo.toml
  gtk4-0.9.7/src/auto/css_provider.rs
  libadwaita-0.7.2/src/auto/application_window.rs
  libadwaita-0.7.2/src/auto/header_bar.rs
  libadwaita-0.7.2/src/auto/status_page.rs
```

The corresponding cached crates.io sparse-index records show 0.9.7, 0.7.2 and
24.0.5 as the highest non-yanked patches in the selected compatible series.
This is cached registry evidence, not a claim about newer incompatible series
or a current security advisory audit. The offline documentation search for
these exact dependencies returned no matches, so their packaged source and
manifests were inspected directly.

gtk4 declares MSRV 1.70; wgpu-core 24.0.5 declares 1.76.
libadwaita 0.7.2 and wgpu 24.0.5 do not declare rust-version in their package
manifests. Full locked Cargo metadata resolves 169 packages, including the four
workspace packages; no declared package MSRV exceeds 1.96. Actual compilation
under 1.96.0 is the compatibility evidence. glib/gio resolve to 0.20.12.
Cargo.lock supplies exact transitive versions and registry checksums.

Version-matched native declarations used:

```text
/tmp/visualysium-native-sysroot/usr/include/libraw/libraw.h
/tmp/visualysium-native-sysroot/usr/include/x86_64-linux-gnu/libheif/heif.h
/tmp/visualysium-native-sysroot/usr/include/gexiv2/gexiv2-metadata.h
/tmp/visualysium-native-sysroot/usr/include/gexiv2/gexiv2-startup.h
/tmp/visualysium-native-sysroot/usr/include/gexiv2/gexiv2-version.h
/tmp/visualysium-native-sysroot/usr/include/lcms2.h
```

Deferred runtime.md candidates were also inspected without adding unused
dependencies: image 0.25.6 declares MSRV 1.70.0, exr 1.73.0 declares 1.61.0,
and zip 2.4.2 declares 1.73.0. image has explicit codec features; its defaults
enable a much wider set. zip's defaults include encryption and multiple
compression codecs; P0b must select only required features after advisory
review. The exact older quick-xml 0.37.2, serde 1.0.219, serde_json 1.0.140,
rayon 1.10.0, sha2 0.10.8 and uuid 1.16.0 records were not available in the
local index. They remain unselected and unverified. No dependency is described
as security-approved; a refreshed advisory audit of Rust and native packages
remains outstanding before accepting untrusted image inputs.

## Observed commands and outcomes

Commands ran with every environment setting from build.md explicitly supplied.
The launcher owns full captured command/gate evidence.

| Command | Observed result |
| --- | --- |
| `rustc +1.96.0 -Vv` | 1.96.0, ac68faa20, x86_64 Linux, LLVM 22.1.2 |
| `cargo generate-lockfile --offline` (initial) | Missing cached `arrayvec` |
| `cargo generate-lockfile` with retry=0, timeout=15 | DNS failure for index.crates.io; elevated retry rejected with “approval request failed” |
| `cargo metadata --no-deps --offline --format-version 1` | Four members, correct dependency direction, binary visualysium and desktop_smoke target discovered |
| `cargo metadata --locked --offline --format-version 1` (after cache availability) | Full 169-package resolution |
| `cargo tree -p visualysium-core -e normal --offline` | Only visualysium-core; no GTK, codecs or wgpu |
| `cargo check --workspace --all-targets --offline` | Passed |
| `cargo test --workspace --lib --bins --offline` | Seven passed: two core, four formats, one GPU; zero failures |
| `cargo fmt --all -- --check` | Passed |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | Passed |
| `cargo test -p visualysium-formats --lib --locked --offline` | Four passed after final PNG checksum correction |
| `cargo build -p visualysium-desktop --bin visualysium --locked --offline` | Passed; real native executable linked |
| `/tmp/visualysium-cargo-target/debug/visualysium --help` | Exit 0; native prerequisite probes ran and GApplication help printed; no GTK window claim |
| Native bridge build script compiled/executed directly with rustc | Three C++ objects compiled and archived; native link directives emitted |
| Desktop resource build script compiled/executed directly with rustc | GResource generated; `gresource list` reports `/io/github/visualysium/Visualysium/style.css` |
| Isolated `desktop_smoke` command in build.md | Target compiled; real GTK initialization failed before window creation |

Core tests assert inclusive limits, separate input/pixel/buffer ceilings,
zero-parameter rejection and arithmetic overflow. Formats tests assert version
buffer checks without output mutation; ABI null/zero/oversized input rejection;
safe input-budget checks; actual native errors for malformed input; successful
metadata open of a tiny PNG; repeated open/close and ICC profile round trips.
RAII destruction is source-reviewed; no sanitizer/leak-count result is claimed.
An empty TIFF was rejected by GExiv2 and replaced with a valid synthetic PNG;
the test does not weaken native error expectations.

The runtime capability probe returned:

```text
LibRaw: 0.21.2-Release, 1182 camera registrations
libheif: 1.17.6
GExiv2: 1402 (0.14.2)
LittleCMS: 2140 (2.14)
HEVC decoder/encoder registrations: false / false
AV1 decoder/encoder registrations: true / true
```

Camera/codec registrations do not prove decode, encoding, alpha, bit depth or
real-camera support. Missing HEVC registrations are an explicit later probe
dependency, not a silently supported format.

## Display restriction and remaining acceptance

The real Rust smoke fails at `adw::init()` with “Failed to initialize GTK”.
Focused diagnosis on the same isolated display also found `xdpyinfo` could not
connect. Xvfb's log reports failure to bind local/unix listeners and
“Cannot establish any listening sockets”. Thus this worker has not demonstrated
GTK window mapping; the test is retained as a required failure, with no skip,
mock or identity substitute. The required elevated retry was rejected with
“approval request failed”. The Lead must rerun the exact isolated command on
its approved display-capable surface. No wider worker sandbox was acquired.

The configured Development Gate has not been run by this Developer; the
launcher runs it after validating the draft. Integration acceptance remains
unverified. This supports only the bootstrap portions of AC-01, AC-02 and AC-11.
Clean rebuild/package installation, live GTK runtime/version/window observation,
current security advisory review and independent acceptance remain outstanding.

P0b still requires real high-depth codecs, RAW RGB16, HEIF/AVIF inputs,
metadata allowlists and LCMS colour transforms. P0c still requires actual Vulkan
hardware compute/readback, CPU agreement, GTK texture ownership/presentation and
clipboard probes. All engine, editor UI, tool, format and final product acceptance
scope in the accepted project plan remains required.


# T007 / att-001 P0b pixel-path development evidence

Developer draft, 2026-12-04. The T005 observations above are preserved as
historical bootstrap evidence. This section supersedes only the earlier
statements that pixel paths had not yet been implemented. It is a technical
P0b milestone; integration acceptance and the full editor remain unverified.

## Accepted boundary and implemented subset

Core now owns immutable `LinearTile` (finite straight RGBA f32, scene-linear
Rec.2020 D65), typed SHA-256 content/source identities, cancellable blob storage,
source records/store, the initial validated single-source document state,
`DocumentSnapshot`, a CPU renderer and typed `Exposure`. Formats exports the
accepted `probe`, `import`, `export` and `compile_colour` service names with
stream/sink/cancellation ownership. No exr/native-library types or pointers
escape these safe public functions. Existing ResourceLimits/native probe APIs
remain available. Original bytes, normalized pixels, source identity and decoder
settings/provenance are retained separately; storage leases retain the memory
store even after its caller drops the original handle. Privacy exports do not
copy original blobs, thumbnails or sidecars.

This is the necessary initial source/colour/headless slice, not the C1/C2
editable graph, UUID document/layer IDs, revision/history/transaction contract,
tile scheduler, disk spill/GC, masks/text or complete operation enum. Initial
sources occupy coordinate (0,0,0); other coordinates fail explicitly. No
competing native image type is exposed. The initial snapshot state and CPU
renderer will need the accepted C1/C2 expansion before full editor consumers.

Exposure multiplies signed RGB by 2^EV, preserves alpha exactly and returns a
numeric failure on overflow. Import rejects nonfinite alpha. EXR nonfinite RGB
is rejected in strict mode or replaced with a counted warning otherwise.
Output clipping is explicit in integer TIFF/HEIF branches; FLOAT EXR bypasses
SDR mapping. Integer quantization uses nearest ties-to-even.

## Measured successful codec rows

| Path | Actual pixel evidence | Scope and limitations |
| --- | --- | --- |
| TIFF16 decode/encode | Immutable 32x16 RGBA fixture, 512 distinct red codes, off-byte-grid channels; all 2,048 u16 channels exact before profile conversion and after lossless document export | libtiff 4.5.1; contiguous, upright, single-page RGB16 with unassociated alpha. Other layouts/associated alpha/pages return Unsupported. Export embeds the selected RGB ICC; HonorEmbedded import uses LCMS float conversion. Full TIFF float/gray/compression/tile/BigTIFF matrix remains unverified. |
| FLOAT EXR decode/encode | 8x4 RGBA, all 128 fixture f32 samples exact, including R=-0.5, G=1.75, B=2 and fractional/zero alpha/hidden RGB; +1 EV doubles RGB only | exr 1.73.0, FLOAT output, Rec.2020 chromaticities, straight alpha, no SDR mapping. Untagged import warns about linear Rec.709; exact fixture comparison explicitly assigns its nominal Rec.2020. Deep/multipart, UINT/subsampled/extra channels fail. HALF/tiled support has not received independent fixture acceptance. Only Rec.709/2020 chromaticities are recognized; other primaries require explicit assignment. |
| Nikon D70s NEF | 3039x2014 developed RGB16, 30,606 distinct codes; every channel exact against separately compiled direct LibRaw reference | Original 12-bit Bayer fixture, camera WB available, alpha=1. Original bytes retained and compared through public import. |
| Fujifilm X-E1 RAF | 4952x3288 developed RGB16, 50,171 distinct codes; every channel exact against direct reference | Original 12-bit X-Trans fixture, camera WB available, alpha=1. Original bytes retained and compared through public import. |
| HEIC decode | 32x16, 10-bit RGBA, 726 distinct decoded channel codes, 1,536 samples off the 8-bit grid; 207 distinct working red values | libheif 1.17.6 with actual x265/decode plugins; NCLX 1/13/6, full range, straight alpha. |
| AVIF decode | 32x16, 10-bit RGBA, 715 distinct decoded channel codes, 1,530 off-grid samples; 201 distinct working red values | Actual aom/decode plugins; same declared NCLX domain. |
| HEIC encode 8/10 | Both fixture imports encoded and decoded again with dimensions/depth/alpha asserted; x265 HEVC encoder 3.5+1-f0c1022b6 | 8-bit max alpha difference 0.00195504, 10-bit alpha exact. Codec lossless mode requested, but RGB conversion/SDR clipping/quantization means no overall lossless-RGB promise. |
| AVIF encode 8/10 | Both imports encoded and decoded again; AOMedia Project AV1 Encoder v3.8.2 | Same measured alpha bounds; eight actual encode attempts across the two inputs and two containers/depths. |

RAW settings are output_bps=16, gamm=1/1, no_auto_bright=1, bright=1,
output_color=1, half_size=0, exp_correc=0, automatic WB off, camera WB when
available with recorded daylight fallback, highlight=3, user_qual=3,
user_flip=0, default camera black/white. These are currently the fixed supported
initial development settings; EV is configurable and applied exactly once in
float. Sensor orientation remains source-native at this initial RAW boundary;
full orientation/metadata normalization needs the later formats slice.
Normalize native u16/65535 directly, then linear Rec.709→Rec.2020; never apply
an inverse sRGB transfer to RAW. Standard development has a 1/65535 quantization
step and can clip headroom/negative values before the float engine. The engine
cannot recover that information. The exact original files and settings remain
available for redevelopment; this is not a float-developed LibRaw API claim.

The two-thread Fuji reference comparison exposed low-bit differences (first
observed mismatch 511 versus 507). Single-thread reference and product output
were exact. The production bridge therefore uses an RAII OpenMP scope selecting
one thread and restoring the caller's setting. Performance and other thread
counts remain unverified. A synthetic 65,536-level RGB16 ramp crosses the same
native checked copy function used by real processed bitmaps and the same Rust
normalization routine; it detects byte reduction independently of real photos.

HEIF uses decoder-managed YCbCr/range conversion, then exactly one explicit
transfer decode and primaries conversion. Actual fixture observations are sRGB
NCLX only. PQ (203 nits reference white) and scene HLG (.75 reference white)
have endpoint/reference algorithm tests, but real PQ/HLG, 12-bit, ICC HEIF,
sequences/multiple images and other NCLX combinations have not passed fixture
acceptance. Unsupported profile/primaries/transfer/matrix combinations fail.
The successful encode probes explicitly preserve NCLX in the output options;
registration flags alone were never treated as codec evidence.

## Colour transform/proof evidence

Input is the independent linear Rec.2020 ICC fixture: D65 xy=(.3127,.3290),
primaries (.708,.292),(.170,.797),(.131,.046), gamma=(1,1,1).
Output/proof is LCMS standard sRGB, serialized and reopened by both paths,
with relative and absolute output intents, absolute proof intent and BPC=true.
LCMS handles stay within a native call and are RAII-destroyed. Alpha bypasses
RGB profile transforms. The independent direct C++ reference handles profiles
and transforms itself and does not call the product bridge.

All 264 samples (including negative/extended values, neutral gray, primaries
and a deterministic colour set) match the direct LCMS 2.14 float/proof reference
with maximum component error 0 for all four intent/proof configurations.
The 18% linear neutral matches the independently expected sRGB transfer value.
An initial discrepancy of 0.00140143 came from comparing an un-serialized
reference profile against a reopened product profile; both now use the same
serialized profile bytes, preserving their independently specified settings.

`compile_colour` builds an immutable 65^3 tetrahedral LUT with identity input
shaper over bounded [0,1] RGB. It validates 1,024 additional deterministic samples
against LCMS using actual output-profile→D50 Lab and CIEDE2000, rejecting
mean>1 or max>2. The separate 257-point fixture comparison measured ΔE00 mean
0.01026519 and max 0.22560745; maximum encoded component difference was
0.02421196. Extended values are rejected by this bounded evaluator and must use
the matrix or worker-local LCMS float route. No GPU/proof display acceptance is
claimed. Full profile-class/gamut-warning/presentation integration remains open.

## Dependency and advisory review

Selected new Rust dependencies: exr=1.73.0 (defaults off) and sha2=0.10.8
(defaults off). The local-docs search returned no matching documentation;
version-matched registry source and native headers are the primary references,
listed in docs/licenses/T007-dependencies.md. Offline resolution initially
failed on bit_field; the host populated the cache, after which locked offline
compilation worked. No worker network escalation or package installation ran.

Limited manual RustSec review used the actual advisory files at database commit
8dd68b7c17215d78c6e099d5b13e1443128276df against selected lockfile versions:

| Selected package | Advisory range conclusion |
| --- | --- |
| sha2 0.10.8 | RUSTSEC-2021-0100 patched >=0.9.8 |
| crossbeam-deque 0.8.8 | RUSTSEC-2021-0093 patched >=0.8.1 |
| crossbeam-epoch 0.9.21 | RUSTSEC-2026-0204 patched >=0.9.20 |
| crossbeam-utils 0.8.23 | RUSTSEC-2022-0041 patched >=0.8.7 |
| generic-array 0.14.7 | RUSTSEC-2020-0146 patched >=0.13.3 |
| smallvec 1.16.6 | 2018-0003, 2018-0018, 2019-0009, 2019-0012 and 2021-0003 are outside affected ranges; newest relevant 1.x threshold >=1.6.1 |
| zerocopy 0.8.66 | RUSTSEC-2023-0074 patched >=0.7.31 |

No crate advisory files were found for the selected exr, bit_field, half,
lebe, zune-inflate, miniz_oxide, rayon-core, digest, crypto-common,
block-buffer, typenum, simd-adler32, adler2 or zerocopy-derive entries.
This is a manual limited dependency review, not cargo-audit or a full workspace
security audit. Native Ubuntu security status is separate and unverified.
Observed libtiff-dev/libtiff6 package: 4.5.1+git230720-4ubuntu2.7.
Native decoders remain in-process and may allocate internal buffers beyond the
checked Rust image/input/output buffers; this is not sandbox isolation or an
aggregate memory reservation guarantee.

## Focused verification and unresolved scope

All commands use the explicit cache/native/plugin environment in docs/build.md.
The final focused suite has 16 tests: 4 core, 5 formats unit, 4 formats codec/
boundary, 2 RAW and 1 colour. Exact captured observations follow below.
Strict clippy covers all core/formats targets including the registered headless
example; formatting is checked. The dependency tree has no GTK, GDK, adwaita
or wgpu package. Both real headless examples exit 0: TIFF import/+1 EV exports
8,694-byte FLOAT EXR; signed EXR import/+1 EV exports 1,014-byte FLOAT EXR.
The latter intentionally records the required untagged linear Rec.709 assumption.

Only the P0b portions of AC-02 (headless boundary), AC-03 (precision/colour),
AC-06 (the measured codec rows) and AC-11 (focused verification/evidence) are
supported here. The configured development gate belongs to the launcher and
has not been run by this Developer. The tester-owned bootstrap-only dependency
assertion is known to need its next-stage update and remains untouched.
Independent codec/colour integration acceptance remains unverified.

Metadata policy defaults to RemoveLocation, originals/metadata stay retained,
and exports exclude original bytes. The P0b writers currently omit other source
metadata too; Keep export returns Unsupported. Preserving non-location
allowlisted metadata, orientation normalization for all formats and creator/
copyright selection remain unfinished. Full native persistence, PNG/JPEG/WebP/
ORA and other codec rows, full upstream working-format parity inventory,
editable transactions, tiled scheduling, GPU/GTK bridge, editor tools/UI,
packaging and release acceptance remain required. No overall codec-matrix or
full-editor completion is claimed.

## Captured final focused observations

Final core/formats/colour boundary command:

```text
running 4 tests
test limits::tests::inclusive_limits_and_separate_budgets ... ok
test limits::tests::rejects_zero_and_overflow_before_allocation ... ok
test ops::tests::exposure_preserves_signed_extended_and_alpha_and_rejects_overflow ... ok
test storage::tests::leases_keep_original_storage_alive ... ok
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
running 5 tests
test heif::tests::hdr_transfer_reference_endpoints ... ok
test tests::native_abi_checks_lengths_without_touching_output ... ok
test tests::rejects_empty_and_over_budget_before_native_parser ... ok
test tests::reports_runtime_versions_and_profile_roundtrip ... ok
test tests::repeated_native_rejection_and_success_release_owned_handles ... ok
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
running 1 test
65^3 tetrahedral LUT max channel error=0.024211958; fixture DeltaE00 mean=0.01026518808726232 max=0.22560744115677167; compile also validates 1024 samples
LCMS 2.14 Rec2020 D65 linear fixture -> standard sRGB D65 via ICC D50 PCS, intent=Relative, proof=false, proof intent=absolute BPC=true; 264 samples exact vs direct reference, max abs error=0
LCMS 2.14 Rec2020 D65 linear fixture -> standard sRGB D65 via ICC D50 PCS, intent=Absolute, proof=false, proof intent=absolute BPC=true; 264 samples exact vs direct reference, max abs error=0
LCMS 2.14 Rec2020 D65 linear fixture -> standard sRGB D65 via ICC D50 PCS, intent=Relative, proof=true, proof intent=absolute BPC=true; 264 samples exact vs direct reference, max abs error=0
LCMS 2.14 Rec2020 D65 linear fixture -> standard sRGB D65 via ICC D50 PCS, intent=Absolute, proof=true, proof intent=absolute BPC=true; 264 samples exact vs direct reference, max abs error=0
test lcms_float_proof_reference_and_immutable_tetrahedral_lut ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.11s
running 4 tests
EXR FLOAT: 8x4 signed/extended RGBA exact 128 f32 samples, alpha/hidden RGB retained; +1 EV doubles RGB only
test float_exr_bits_alpha_exposure_and_unsupported_features ... ok
TIFF16: 32x16 RGBA straight; 512 red codes; all 2048 u16 channels exact before profile conversion and document roundtrip
test tiff16_exact_native_channels_and_real_document_roundtrip ... ok
test rejects_budgets_cancel_malformed_and_invalid_domains ... ok
decoded ramp10.heic: HeifObservation { width: 32, height: 16, depth: 10, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 726, off_eight_bit_grid: 1536 }; 207 distinct working red values
encoded av1=false depth=8 encoder=x265 HEVC encoder (3.5+1-f0c1022b6), 1841 bytes; decoded HeifObservation { width: 32, height: 16, depth: 8, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 255, off_eight_bit_grid: 0 }; max alpha error=0.0019550323
encoded av1=false depth=10 encoder=x265 HEVC encoder (3.5+1-f0c1022b6), 2030 bytes; decoded HeifObservation { width: 32, height: 16, depth: 10, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 726, off_eight_bit_grid: 1536 }; max alpha error=0
encoded av1=true depth=8 encoder=AOMedia Project AV1 Encoder v3.8.2, 880 bytes; decoded HeifObservation { width: 32, height: 16, depth: 8, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 255, off_eight_bit_grid: 0 }; max alpha error=0.0019550323
encoded av1=true depth=10 encoder=AOMedia Project AV1 Encoder v3.8.2, 995 bytes; decoded HeifObservation { width: 32, height: 16, depth: 10, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 726, off_eight_bit_grid: 1536 }; max alpha error=0
decoded ramp10.avif: HeifObservation { width: 32, height: 16, depth: 10, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 715, off_eight_bit_grid: 1530 }; 201 distinct working red values
encoded av1=false depth=8 encoder=x265 HEVC encoder (3.5+1-f0c1022b6), 1759 bytes; decoded HeifObservation { width: 32, height: 16, depth: 8, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 254, off_eight_bit_grid: 0 }; max alpha error=0.0019550323
encoded av1=false depth=10 encoder=x265 HEVC encoder (3.5+1-f0c1022b6), 1743 bytes; decoded HeifObservation { width: 32, height: 16, depth: 10, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 715, off_eight_bit_grid: 1530 }; max alpha error=0
encoded av1=true depth=8 encoder=AOMedia Project AV1 Encoder v3.8.2, 886 bytes; decoded HeifObservation { width: 32, height: 16, depth: 8, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 254, off_eight_bit_grid: 0 }; max alpha error=0.0019550323
encoded av1=true depth=10 encoder=AOMedia Project AV1 Encoder v3.8.2, 1000 bytes; decoded HeifObservation { width: 32, height: 16, depth: 10, alpha: true, primaries: 1, transfer: 13, matrix: 6, full_range: true, distinct_codes: 715, off_eight_bit_grid: 1530 }; max alpha error=0
test actual_heic_avif_decode_and_required_encode_rows ... ok
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.08s
```

Final RAW reference and synthetic bridge command:

```text
running 2 tests
test synthetic_rgb16_normalization_has_no_eight_bit_intermediate ... ok
nikon-d70s-bayer.nef: 3039x2014 RGB16, 30606 distinct codes, daylight fallback=false; all channels bit-exact against independent direct LibRaw; LibRaw 0.21.2-Release; OpenMP_threads=1 output_bps=16 gamma=1,1 no_auto_bright=1 bright=1 output_color=1 half_size=0 exp_correc=0 use_auto_wb=0 camera_wb=true daylight_fallback=false highlight=3 user_qual=3 user_flip=0 black/white=camera EV=0 applied once after normalization; linear Rec709 /65535 to Rec2020; RGB16 quantization and decoder headroom clipping
fujifilm-xe1-xtrans.raf: 4952x3288 RGB16, 50171 distinct codes, daylight fallback=false; all channels bit-exact against independent direct LibRaw; LibRaw 0.21.2-Release; OpenMP_threads=1 output_bps=16 gamma=1,1 no_auto_bright=1 bright=1 output_color=1 half_size=0 exp_correc=0 use_auto_wb=0 camera_wb=true daylight_fallback=false highlight=3 user_qual=3 user_flip=0 black/white=camera EV=0 applied once after normalization; linear Rec709 /65535 to Rec2020; RGB16 quantization and decoder headroom clipping
test both_real_cameras_match_direct_libraw_rgb16_reference ... ok
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 52.74s
```

Headless startup/export and dependency observations:

```text
cargo run -p visualysium-formats --example headless_edit --locked --offline -- fixtures/images/ramp16.tiff /tmp/t007-headless-tiff.exr 1
exit=0
TIFF RGB16 straight alpha assigned Srgb
warning: untagged TIFF assumed sRGB
8694 bytes: EXR FLOAT straight RGBA Rec2020 D65; no SDR mapping, metadata removed
```

```text
cargo run -p visualysium-formats --example headless_edit --locked --offline -- fixtures/images/signed-float.exr /tmp/t007-headless-signed.exr 1
exit=0
EXR FLOAT/HALF straight RGBA; LinearRec709; signed/extended values retained
warning: untagged EXR assumed linear Rec709
1014 bytes: EXR FLOAT straight RGBA Rec2020 D65; no SDR mapping, metadata removed
```

```text
cargo tree -p visualysium-core -p visualysium-formats -e normal --locked --offline --prefix none
exit=0
visualysium-core v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-core)
sha2 v0.10.8
cfg-if v1.0.5
cpufeatures v0.2.17
digest v0.10.7
block-buffer v0.10.4
generic-array v0.14.7
typenum v1.20.1
crypto-common v0.1.7
generic-array v0.14.7 (*)
typenum v1.20.1

visualysium-formats v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-formats)
exr v1.73.0
bit_field v0.10.4
half v2.7.1
cfg-if v1.0.5
zerocopy v0.8.66
zerocopy-derive v0.8.66 (proc-macro)
proc-macro2 v1.0.107
unicode-ident v1.0.27
quote v1.0.47
proc-macro2 v1.0.107 (*)
syn v2.0.119
proc-macro2 v1.0.107 (*)
quote v1.0.47 (*)
unicode-ident v1.0.27
lebe v0.5.3
miniz_oxide v0.8.9
adler2 v2.0.1
rayon-core v1.13.0
crossbeam-deque v0.8.8
crossbeam-epoch v0.9.21
crossbeam-utils v0.8.23
crossbeam-utils v0.8.23
crossbeam-utils v0.8.23
smallvec v1.16.6
zune-inflate v0.2.54
simd-adler32 v0.3.10
visualysium-core v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-core) (*)
```

Final `cargo clippy -p visualysium-core -p visualysium-formats --all-targets --locked --offline -- -D warnings`: exit 0.
Final `cargo fmt --all -- --check`: exit 0.

## T007 att-002 corrective draft evidence (2026-12-04)

This pass preserves the P0b implementation and the historical observations above.
The Lead's reversible source checkpoint at
`/tmp/visualysium-T007-att001-source-checkpoint` exists; its copies of import.rs,
heif.rs, formats.rs, headless_edit.rs and both documentation files were compared
with this correction. Core APIs, native bridges, RAW settings, frozen fixtures
and independent acceptance expectations are unchanged.

### Snapshot provenance and transfer precision

The canonical `SourceRecord.provenance` now contains the same detail as
`ImportedDocument.provenance.detail`, including profile policy,
`strict_nonfinite`, `replaced_nonfinite`, and all import warnings. The source
identity includes this detail as before. EXR's preservation statement now says
**finite** signed/extended values are retained. No core schema change is needed.
`nonfinite_exr_disclosure_survives_in_snapshot_source` generates a one-pixel FLOAT
EXR in memory, verifies strict rejection, then imports permissively and constructs
a snapshot after discarding the import wrapper. Its retained source has zero RGB,
alpha 1, replacement count 1, the zero-replacement warning, and the untagged
linear Rec709 assumption. No fixture was edited.

NCLX transfer 15 now uses alpha=1.0993, beta=.0181:
below 4.5*beta=.08145, inverse transfer is V/4.5; at and above that
boundary it is ((V+.0993)/1.0993)^(1/.45). Characteristics 1, 6 and 14
retain the BT.709/10-bit coefficients. Independent decimal constants calculated
with Python's f64 arithmetic test 0, .081, .08144, .08145, .08146, .1, .5 and 1
with absolute tolerance 5e-8. At .5 the 12-bit expected value is .25972083,
versus .2595894 for 1/6/14; their .081 result is also checked.
The coefficient reference supplied and inspected by the Lead is colour-science/
colour v0.4.6, commit `8b59a791ea63d94b138833f6a6f2c50b9878122b`,
`colour/models/rgb/transfer_functions/itur_bt_2020.py`, `CONSTANTS_BT2020`
and `oetf_inverse_BT2020`. The official ITU-R BT.2020-2 PDF was not read.
This numerical correction does not establish real 12-bit or HDR codec acceptance.

### Bounded EXR metadata diagnostic and correction

Cargo.lock pins exr 1.73.0. A focused offline documentation query returned no
matching indexed documentation. The actual installed version was then inspected
at `/tmp/visualysium-cargo-cache/registry/src/index.crates.io-1949cf8c6b5b557f/exr-1.73.0/`:

- `src/meta/mod.rs:375-393`: `read_from_buffered` calls the unvalidated header
  parser; it does not receive this application's resource limits.
- `src/meta/attribute.rs:1778-1783`: serialized attribute values use
  `u8::read_vec(byte_size, 128, None, ...)`, with no hard maximum.
- `src/meta/attribute.rs:1498-1511`: preview dimensions determine an RGBA byte
  count using checked multiplication, followed by
  `i8::read_vec(byte_count, 4*1024*1024, None, ...)`.
- `src/io.rs:280-283,299-316`: `read_vec` initially reserves
  min(requested count, soft maximum); the loop resizes before reading. Soft
  maxima are increments, not total allocation ceilings. A short preview can
  therefore request up to 4 MiB before the missing pixel payload is detected.

The test `exr_metadata_payload_and_preview_preflight` directly runs the dependency
metadata parser on an in-memory copy of the signed EXR with a 1025-byte custom
attribute and, separately, a complete 16x32 RGBA preview (2056 serialized bytes).
Both parse successfully despite the caller's 1024-byte buffer ceiling; the
fixture image itself requires only 512 decoded bytes. This reproduces the missing
caller ceiling for complete metadata, rather than inferring it from file size.
The malformed-preview allocation amount is source-derived, not an allocator
measurement or a reproduced OOM.

A borrowed-slice preflight now walks the single-part attribute framing before
either EXR parser pass. It checks each declared attribute payload against the
buffer ceiling and actual remaining bytes. Preview dimensions must fit the
ceiling and exactly match the declared preview payload before parsing. The
regression rejects the two complete oversized attributes and a short 1024x1024
preview with `BufferBytes`; a short 2x2 preview returns invalid metadata framing.
There is no new generic validator or reservation subsystem.

This fixes the proven attribute/preview preflight seam only. Vector spare
capacity, decoded metadata object overhead, cumulative attributes, the two
metadata parser passes, retained original/normalized copies and decoder scratch
are **not** an aggregate memory reservation guarantee. C2 must reserve aggregate
live memory, account for metadata object/capacity amplification and simultaneous
parser/decoder buffers, and reduce duplicate metadata retention under that
budget. Native internal allocations remain a separately recorded limitation.

### Focused commands and actual headless consumer

Every Cargo command below used the exact explicit cache/native/plugin/PATH
environment from docs/build.md and the original T007 handoff; all operated
offline from the work root.

```text
cargo test -p visualysium-core -p visualysium-formats --lib --test formats --test colour --locked --offline -- --nocapture
exit=0; core unit 4, formats unit 6, colour 1, formats regression 6: 17 passed, 0 failed/ignored
cargo clippy -p visualysium-core -p visualysium-formats --all-targets --locked --offline -- -D warnings
exit=0
cargo fmt --all -- --check
exit=0
```

The rerun includes actual TIFF16/FLOAT EXR round trips, real HEIC/AVIF decode
and all eight existing 8/10-bit encode rows, and the direct LCMS reference
comparison. Their observations match the existing rows above. The expensive
unchanged two-camera LibRaw comparison was not rerun: its exact att-001
52.74-second result above is reused, including all-channel bit-exact matches and
30606/50171 distinct codes. This is reused evidence, not a fresh camera run.

The real `headless_edit` consumer was executed six times on isolated temporary
copies using the command form:

```text
cargo run -p visualysium-formats --example headless_edit --locked --offline -- INPUT OUTPUT 1
```

| Input copy | Destination | Exit | Observed result |
| --- | --- | --- | --- |
| ramp16.tiff | fresh output EXR | 0 | 8694 bytes, EXR magic |
| ramp16.tiff | same existing output EXR | 1 | AlreadyExists; all 8694 bytes unchanged |
| ramp16.tiff | input itself | 1 | AlreadyExists; all 4328 input bytes unchanged |
| signed-float.exr | fresh output EXR | 0 | 1014 bytes, EXR magic |
| signed-float.exr | same existing output EXR | 1 | AlreadyExists; all 1014 bytes unchanged |
| signed-float.exr | input itself | 1 | AlreadyExists; all 955 input bytes unchanged |

The harness uses `tempfile.TemporaryDirectory`, copies each frozen input with
`read_bytes`/`write_bytes`, runs the command through `subprocess.run` with the
explicit environment, saves output bytes before each failure case, and asserts
exact byte equality afterwards. It also asserts original input bytes after
every invocation. Input SHA-256 values:
`a99fdd5a617bf5d5caf32511a09f2ab4604d96bbcbee542ff534725174d5fddc`
(TIFF) and `1b7ce77c126baca4fdb58843c65587390b51647cf5142c15a1c11a15586170cc`
(EXR). The public stream-export contract is unchanged. Checked new-file creation
protects existing files; a failed export may still leave a newly created file.
Durable atomic/path saving remains later work.

The launcher owns the configured Development Gate and will run it after draft
validation. No gate or worker Xvfb was launched by this attempt. Independent
integration acceptance, including T008 verification, remains unverified.


# T009 / att-001 P0c Developer draft — 2026-12-04

This section supersedes the bootstrap-only description for GPU/desktop source.
It records source-focused development checks, not independent acceptance.
Before the first edit, all 26 existing scoped files were compared byte-for-byte
with `/tmp/visualysium-T009-source-checkpoint`; every comparison matched. That
reversible copy remains intact. No core/formats source, fixtures, independent tests,
control state, manifest dependencies or lockfile were changed.

## Implemented seams and runnable assertions

- `visualysium-gpu` acquires a Vulkan adapter/device and has a dedicated exposure
  diagnostic, not a second production Renderer. WGSL writes straight f32 RGB on
  signed/extended [-4,16] input; alpha includes 0, 1e-9, .01, .5, 1. Each workload
  is compared with core `OperationKind::Exposure` at EV=1. The actual execution
  gate checks finite values, exact alpha and straight/premultiplied errors against
  exposure atol=2e-6, rtol=2e-5. This diagnostic intentionally uses only exposure.
- Widths 1,63,64,65,257 at height 7 exercise aligned and non-aligned final rows.
  CPU core SDR conversion follows float readback, preserving original f32 samples.
  The resulting encoded, premultiplied RGBA8 bytes cross an actual Vulkan texture
  upload/copy/map path. Each staging allocation is explicitly cleared, 256-byte
  row alignment is checked, padding must remain zero and stripping must reproduce
  the packed input exactly. A mutable private executor uses one staging slot,
  released only after callback completion/view release/unmap. No later full
  scheduler/resource-cache/device-loss contract is claimed.
- Desktop owns checked immutable display bytes through `glib::Bytes::from_owned`.
  Only GTK's main thread creates `R8g8b8a8Premultiplied` MemoryTexture objects.
  A widget snapshots its cached texture over a separate checkerboard. Original
  hidden RGB is retained; zero-alpha display RGB is zero. Quantization clips only
  at presentation and rounds ties to even. A shared per-canvas generation rejects
  stale/cancelled worker completions; three outstanding jobs maximum includes
  cancelled but unfinished workers. GLib timeout polling never waits for compute.
- The comprehensive single-case native probe maps a window, shows a transparency
  ramp and imported TIFF, converts actual required-hardware readback bytes to GDK,
  and checks real native snapshot pixel boundaries at explicit scale 1 or 2.
  Delayed older work, newer work, cancellation and mailbox overflow have assertions.
  It exercises native ContentProvider PNG stream writes, exact Clipboard PNG MIME
  reads, and texture set/read fallback. A real entry receives XTest input through
  xdotool for letters/numbers/Ctrl+A/C/V/Z/Enter/Tab. The existing `desktop_smoke`
  target and all its resource/window assertions are preserved unchanged.

## Observed focused checks

Commands use the explicit per-command native/Cargo environment in the T009 section
of `docs/build.md`. The final source-focused transcript follows. Naga validation
is a static shader check and is not GPU execution evidence.

```text
$ cargo fmt --all
exit=0 duration_seconds=0.076

$ cargo test -p visualysium-gpu -p visualysium-desktop --lib --test capabilities --locked --offline
   Compiling visualysium-gpu v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-gpu)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.22s
     Running unittests src/lib.rs (/tmp/visualysium-cargo-target/debug/deps/visualysium_desktop-38175d41565588aa)

running 2 tests
test canvas::tests::frame_bounds_alpha_hidden_rgb_and_scale ... ok
test canvas::tests::reference_import_to_display_matches_encoded_srgb_within_one_code ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running unittests src/lib.rs (/tmp/visualysium-cargo-target/debug/deps/visualysium_gpu-ccfdb425949dbf0a)

running 2 tests
test tests::native_selection_and_readback_budget ... ok
test readback::tests::rows_are_aligned_bounded_and_padding_is_checked ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/capabilities.rs (/tmp/visualysium-cargo-target/debug/deps/capabilities-39cb858ecdb45757)

running 2 tests
test final_byte_layout_accounts_padding_in_budget ... ok
test exposure_shader_validates_with_the_pinned_wgpu_parser ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

exit=0 duration_seconds=0.259

$ cargo clippy -p visualysium-gpu -p visualysium-desktop --all-targets --locked --offline -- -D warnings
    Checking visualysium-gpu v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-gpu)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.11s
exit=0 duration_seconds=0.155

$ cargo run -p visualysium-gpu --example compute_probe --locked --offline -- --require-hardware
   Compiling visualysium-gpu v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-gpu)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.36s
     Running `/tmp/visualysium-cargo-target/debug/examples/compute_probe --require-hardware`
Error: "no eligible Vulkan adapter (hardware required when requested)"
exit=1 duration_seconds=0.461
```

The desktop linkage/startup-build checks below also passed after the final
canvas/presenter/clipboard edits; the later change added only the Naga shader test.
Neither native test executable was run on a display in this worker.

```text
$ cargo test -p visualysium-desktop --test desktop_smoke --test presentation_probe --no-run --locked --offline
   Compiling visualysium-desktop v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-desktop)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.64s
  Executable tests/desktop_smoke.rs (/tmp/visualysium-cargo-target/debug/deps/desktop_smoke-7598b5510b4a61f8)
  Executable tests/presentation_probe.rs (/tmp/visualysium-cargo-target/debug/deps/presentation_probe-08e61a6617817c1a)
exit=0 duration_seconds=0.673

$ cargo build -p visualysium-desktop --bin visualysium --locked --offline
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.05s
exit=0 duration_seconds=0.076

$ cargo fmt --all -- --check
exit=0 duration_seconds=0.073
```

The strict hardware command was first attempted with the Cargo cache/target
environment only, then repeated with the complete explicit native environment to
exclude a missing loader search path. Both returned the same exact adapter failure
and exit 1. There was no software substitution and no enumeration-only success.
No GPU device, compute result, output hash, measured GPU error or transfer timing
was obtained in this worker. The six passing tests prove host-independent layout,
static shader validity, frame validation, hidden-RGB preservation and actual
formats/core import-to-display conversion within one encoded sRGB code point.

## Primary API references actually consulted

The offline local-docs query returned no matching excerpt. Version-matched cached
primary sources were used directly under
`/tmp/visualysium-cargo-cache/registry/src/index.crates.io-1949cf8c6b5b557f/`:

- `wgpu-24.0.5/src/api/instance.rs`, `adapter.rs`, `device.rs`, `buffer.rs`,
  `command_encoder.rs` and `wgpu-24.0.5/src/lib.rs` (device request, poll, asynchronous
  mapping, texture-buffer copy descriptors, pinned Naga re-export).
- `gtk4-0.9.7/src/subclass/widget.rs`, `src/auto/widget.rs`, `snapshot.rs`,
  `editable.rs` and `entry.rs` (native snapshot and focus/editing APIs).
- `gdk4-0.9.6/src/auto/memory_texture.rs`, `content_provider.rs`, `clipboard.rs`,
  `texture.rs`, `texture_downloader.rs`, plus `gdk4-0.9.6/src/clipboard.rs`
  (immutable byte ownership, exact PNG stream APIs and texture fallback).
- `gio-0.20.12/src/auto/input_stream.rs`, `output_stream.rs`,
  `memory_output_stream.rs` and `gsk4-0.9.6/src/auto/renderer.rs`.

Compilation/linkage proves availability against the pinned GTK4.14 feature set,
not runtime presentation/clipboard/focus correctness.

## Unresolved host and display rows

| Row | Observed status / required follow-up |
| --- | --- |
| Hardware Vulkan dispatch/readback | Worker strict run failed: no eligible Vulkan adapter. Lead must run the documented `compute_probe --require-hardware` on the approved GPU host and retain its complete adapter/limits/hash/error report. |
| Native window/resource smoke | Existing genuine prior T007/T008 host evidence remains historical. T009 native binaries link; changed shell has not been mapped here. Lead must rerun `desktop_smoke`. |
| GPU-to-GTK ramp/reference/alpha | Runnable comprehensive probe links, runtime pending host execution. No success from compilation alone. |
| Scale 1 and scale 2 physical pixels | Separate host processes documented; native snapshot/framebuffer assertions are pending. |
| Async stale/cancel/three-slot ownership | Bounds are implemented; comprehensive real-main-context assertions are pending host execution. |
| PNG stream/clipboard/texture fallback | Pinned APIs compile and link; actual native read/write assertions pending. Exact PNG stream preservation is scoped to this provider, not external application ownership or full PNG16 paste. |
| Real native text focus | Private Xvfb/xdotool commands documented and binary linked; runtime assertions pending. No IME/remapping acceptance claim. |
| X11 active monitor ICC | Current seam uses an explicit sRGB assumption. Active monitor profile discovery and app-managed monitor transform proof are not implemented/verified in this seam; a managed X11 session, real profile and double-transform check remain required. Private Xvfb has no physical monitor/compositor proof. |
| Wayland output ownership | No Wayland run. sRGB SDR bytes are the baseline; compositor/profile identity and actual output transform remain unverified. Never add a physical monitor transform to this path in parallel with compositor conversion. |
| Window moves/profile epochs | No real multi-monitor/window-move verification; remains independently required. |
| Development / Integration gates | Configured Development Gate is launcher-owned and was not invoked. Independent T010 hardware/native acceptance remains unverified. |

Exact executable host commands and all per-command environment values are in
`docs/build.md`. Follow-up scope still excludes full C2 kernel families/scheduling,
performance acceptance, complete resource-cache/device-loss behavior, F8/D10/V5
clipboard workflows, final editor interface and full action/IME acceptance.


# T009 / att-002 keyboard/focus correction draft — 2026-12-04

This is a source-focused Developer draft. It preserves the att-001 section above
and `/tmp/visualysium-T009-att001-source-checkpoint`. Before writing, all seven
existing paths in the att-002 write scope matched that checkpoint by SHA-256.
Only `presentation_probe.rs`, `docs/build.md` and this document changed in this
attempt. Production app/canvas/clipboard code, GPU code, fixtures, desktop_smoke
and independent acceptance tests remain untouched.

## Diagnosis boundary and test correction

The observed host failure is Lead's att-001 scale-1 result: after native texture,
async, physical scale-1 pixel, PNG stream and texture-fallback checks, the first
keyboard assertion found `""` instead of `"abc123"` (exit 101). Lead's materially
different private D-Bus/`GTK_IM_MODULE=simple` run failed identically. IBus is not
a proven cause. Scale 2 did not run after the failure.

Source inspection found that the test ignored `entry.grab_focus()`'s boolean,
requested widget focus before X11 toplevel focus, and asserted neither GTK active
state nor root focus before typing. `create_window` has no key controller. No
concrete production focus defect was established, so production code is unchanged.
The source establishes an unchecked input precondition; it does **not** establish
whether activation replaced focus, the original focus request failed, or input
was lost elsewhere on Lead's host.

The corrected Developer-owned probe records the original focus request's result
and the mapped/active/root-focus state before and after the existing real X11
`windowfocus --sync` operation. It records native focused-window geometry and
entry bounds. After X11 focus it requests entry focus again, checks its boolean,
and requires an active, mapped window and a mapped, sensitive entry with root
focus in the entry or its descendant. A GtkEntry may delegate focus to its internal
text widget; checking only `entry.has_focus()` would be incorrect. A capture-phase
key observer logs at most 16 key events and always returns `Proceed`, leaving GTK
editing behavior intact. The first text assertion includes final focus state and
key count if it fails. No typing is replaced with set_text or handler invocation;
no assertion, sleep duration, rendering/colour/readback path or keyboard row is
removed or weakened. No pointer targeting or screen-coordinate assumption is added.

The original focus observation followed by post-activation focus repair lets the
host log distinguish focus loss on activation from a failed initial request. A
failure with active entry-owned focus and zero captured keys points to delivery
before GTK capture; captured keys with empty text point further into GTK editing
or input-method handling. These are diagnostic interpretations, not observed host
results. The correction and actual failure cause both require the next host run.

The pinned dependency is gtk4 Rust 0.9.7 (`Cargo.lock`). An offline local-docs query
for its focus API returned no excerpt. Primary cached references inspected were
`/tmp/visualysium-cargo-cache/registry/src/index.crates.io-1949cf8c6b5b557f/gtk4-0.9.7/src/auto/widget.rs`,
`window.rs`, `root.rs`, and `native.rs`, plus the installed GTK GIR
`/tmp/visualysium-native-sysroot/usr/share/gir-1.0/Gtk-4.0.gir`, method
`gtk_widget_grab_focus` (focus may belong to a descendant; boolean reports success).
Compilation confirms availability; it does not prove host focus behavior.

## Lead-supplied hardware and native observations reused

Provenance: the att-002 task handoff reports Lead's approved-host execution, not
worker execution. Lead's `compute_probe --require-hardware` exited 0 on NVIDIA
GeForce RTX5090, vendor 4318/device 11141, DiscreteGpu, Vulkan, driver 595.99.02.
Widths 1, 63, 64, 65 and 257 at height 7 executed, including padded rows, with max
absolute/relative f32 errors 0. Lead's native run also executed those hardware
rows with max premultiplied error 0 and exact alpha before the text failure.
These are tiny-workload observations; they do not establish general performance,
full C2 kernel coverage or independent integration acceptance. The earlier worker
no-adapter and Xvfb-socket failures are reused as environment limitations and were
not retried. The historical att-001 source/report are preserved.

## Focused checks on this draft

All commands below use the explicit cached native/Cargo/plugin environment in
`docs/build.md`'s `p0c` function. These rerun the six successful check categories
from att-001, with formatting restricted to the changed Rust file before the
workspace formatting check. All six headless tests were rerun, not merely reused.
The first development compile exposed an ambiguous `EntryExt`/`WidgetExt`
`is_visible` call (E0034, exit 101); qualifying `WidgetExt::is_visible` corrected it.
The following transcript is from the final source after that correction.

```text
$ rustfmt --edition 2021 crates/visualysium-desktop/tests/presentation_probe.rs
exit=0 duration_seconds=0.023

$ cargo test -p visualysium-desktop --test desktop_smoke --test presentation_probe --no-run --locked --offline
   Compiling visualysium-desktop v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-desktop)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.57s
  Executable tests/desktop_smoke.rs (/tmp/visualysium-cargo-target/debug/deps/desktop_smoke-7598b5510b4a61f8)
  Executable tests/presentation_probe.rs (/tmp/visualysium-cargo-target/debug/deps/presentation_probe-08e61a6617817c1a)
exit=0 duration_seconds=0.601

$ cargo test -p visualysium-gpu -p visualysium-desktop --lib --test capabilities --locked --offline
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.04s
     Running unittests src/lib.rs (/tmp/visualysium-cargo-target/debug/deps/visualysium_desktop-38175d41565588aa)

running 2 tests
test canvas::tests::frame_bounds_alpha_hidden_rgb_and_scale ... ok
test canvas::tests::reference_import_to_display_matches_encoded_srgb_within_one_code ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running unittests src/lib.rs (/tmp/visualysium-cargo-target/debug/deps/visualysium_gpu-ccfdb425949dbf0a)

running 2 tests
test readback::tests::rows_are_aligned_bounded_and_padding_is_checked ... ok
test tests::native_selection_and_readback_budget ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/capabilities.rs (/tmp/visualysium-cargo-target/debug/deps/capabilities-39cb858ecdb45757)

running 2 tests
test final_byte_layout_accounts_padding_in_budget ... ok
test exposure_shader_validates_with_the_pinned_wgpu_parser ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

exit=0 duration_seconds=0.077

$ cargo clippy -p visualysium-gpu -p visualysium-desktop --all-targets --locked --offline -- -D warnings
    Checking visualysium-desktop v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-desktop)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.19s
exit=0 duration_seconds=0.237

$ cargo build -p visualysium-desktop --bin visualysium --locked --offline
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.07s
exit=0 duration_seconds=0.097

$ cargo fmt --all -- --check
exit=0 duration_seconds=0.071

```

The six tests cover frame bounds/alpha/hidden RGB/scale arithmetic, actual
formats/core reference import-to-display conversion, adapter selection/readback
budget, row alignment/padding, final byte-layout budget and pinned shader parsing.
The desktop binary build and both native test executable builds pass, providing
linkage/build smoke only. Native startup and the changed keyboard regression
cannot execute in this worker's known display/hardware constraints. No synthetic
unit test can substitute for the native focus/input row, so no mock focus test
was added. All letters/numbers/Ctrl+A/C/V/Z/Enter/Tab expectations remain present.

## Pending host verification and proposed disposition

Run the exact corrected-source scale-1 and scale-2 `presentation_probe` commands
in `docs/build.md`, with its complete `p0c` environment, on Lead's approved host.
The commands select the existing comprehensive native case with `--exact` and
retain `--nocapture` so the focus/input diagnostics are available. There is no
input-module/environment-only workaround. Retain both stdout and stderr.

No corrected native runtime result, root-cause confirmation, native startup
smoke, scale-2 result, IME acceptance, performance acceptance or monitor/compositor
colour acceptance is claimed. If the first text assertion still fails, its
active/root/native-focus and captured-key observations are required before any
further correction. Launcher owns the configured Development Gate; it was not
invoked here. T010 independent acceptance and full Integration remain unverified.
Disposition: return this candidate correction and diagnosis instrumentation for
Lead's actual host run; do not finalize or close project state.

# T009 / att-003 atomic native Undo correction draft — 2026-12-04

This Developer draft changes only `presentation_probe.rs`, `docs/build.md` and
this document. Before editing, all three matched Lead's reversible
`/tmp/visualysium-T009-att002-source-checkpoint` byte for byte, with SHA-256:

```text
daa612393da521ce74e0147fbae122a433a7c4d39e62e47f57e12c27541ad59d  crates/visualysium-desktop/tests/presentation_probe.rs
81bb66267964a8a63a2654ff772be88a961310d4e2e913be216345cd25f9db2c  docs/build.md
c9d227f7253a7a430f61b1a0b5e59e9e501c86d24f2c2c956b91758ecc67bca5  docs/feasibility.md
```

The att-001/att-002 evidence above remains historical and is preserved verbatim.
Their source checkpoints and reports were not overwritten. Production GPU,
app/canvas/clipboard source, fixtures and independent tests are unchanged.

## Supplied host result and corrected expectation

Provenance: Lead's att-003 handoff reports an approved-host rerun of att-002
source using the documented private Xvfb scale-1 command. Hardware compute and
readback passed again. Before typing, diagnostics reported active=true,
mapped=true, root_focus=GtkText and entry_owns_focus=true. All `abc123` keys
reached GTK; typing, selection, copy and paste passed and reached `abc123abc123`.
Actual Ctrl+Z then produced `""`, failing the expectation of `"abc123"` at
presentation_probe.rs:334 (exit 101). Scale 2 did not run because that sequential
host run stopped at scale 1. These are Lead observations, not worker execution.

This bounds the old unchecked focus setup issue: post-X11 entry focus and the
input preconditions worked on that host run. The exact cause of the earlier
att-001 missing text remains unproven; the new failure does not show missing
typing or establish IBus causality. No production focus defect is established.

The accepted native-widget contract requires Ctrl+A/C/V/Z ownership. It does
not require rapid typing and paste to form separate undo groups. The former
`abc123abc123 -> Ctrl+Z -> abc123` oracle assumed that grouping. Native text
history is also distinct from the application's image/document undo contract.
Lead's observed combined Undo is therefore not classified as an application
defect.

The revised oracle checks exactly one atomic edit: assert the focused entry is
empty, type one `x` through the existing actual XTest route, assert `x`, send
actual Ctrl+Z and assert empty. It then types `abc123` and retains the exact
selection, copy, paste-to-`abc123abc123`, Enter activation and Tab traversal
checks. Undo still has a strict expected result; arbitrary outcomes are not
accepted. No programmatic text assignment, handler invocation or additional
sleep is used to force history grouping.

All focus preconditions and bounded diagnostics, float/texture/clipboard/scale/
async assertions, private-display checks and actual input route are retained.
The observer still logs at most 16 keys and returns `Proceed`. The new Undo
assertion includes focus state on failure. The native regression is the existing
comprehensive case; a mocked headless test would not prove GTK shortcut ownership.

## Focused verification and remaining host work

Commands use the unchanged complete `p0c` native/Cargo/plugin environment from
`docs/build.md`. The six unchanged headless/unit checks and their coverage are
documented in the att-002 transcript above; this cheap focused suite was also
rerun successfully on att-003. No unrelated expensive suite was rerun.
Exact current commands, results and measured durations follow.

<!-- T009 att-003 focused transcript follows. -->

```text
$ rustfmt --edition 2021 crates/visualysium-desktop/tests/presentation_probe.rs
exit=0 duration_seconds=0.024

$ cargo test -p visualysium-desktop --test desktop_smoke --test presentation_probe --no-run --locked --offline
   Compiling visualysium-desktop v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-desktop)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.53s
  Executable tests/desktop_smoke.rs (/tmp/visualysium-cargo-target/debug/deps/desktop_smoke-7598b5510b4a61f8)
  Executable tests/presentation_probe.rs (/tmp/visualysium-cargo-target/debug/deps/presentation_probe-08e61a6617817c1a)
exit=0 duration_seconds=0.56

$ cargo test -p visualysium-gpu -p visualysium-desktop --lib --test capabilities --locked --offline
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.04s
     Running unittests src/lib.rs (/tmp/visualysium-cargo-target/debug/deps/visualysium_desktop-38175d41565588aa)

running 2 tests
test canvas::tests::frame_bounds_alpha_hidden_rgb_and_scale ... ok
test canvas::tests::reference_import_to_display_matches_encoded_srgb_within_one_code ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running unittests src/lib.rs (/tmp/visualysium-cargo-target/debug/deps/visualysium_gpu-ccfdb425949dbf0a)

running 2 tests
test readback::tests::rows_are_aligned_bounded_and_padding_is_checked ... ok
test tests::native_selection_and_readback_budget ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/capabilities.rs (/tmp/visualysium-cargo-target/debug/deps/capabilities-39cb858ecdb45757)

running 2 tests
test final_byte_layout_accounts_padding_in_budget ... ok
test exposure_shader_validates_with_the_pinned_wgpu_parser ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

exit=0 duration_seconds=0.075

$ cargo clippy -p visualysium-gpu -p visualysium-desktop --all-targets --locked --offline -- -D warnings
    Checking visualysium-desktop v0.1.0 (/home/alik/workspace/codexspace/repos/visualysium-rust/crates/visualysium-desktop)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.18s
exit=0 duration_seconds=0.227

$ cargo build -p visualysium-desktop --bin visualysium --locked --offline
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.07s
exit=0 duration_seconds=0.098

$ cargo fmt --all -- --check
exit=0 duration_seconds=0.067

```

The native target and desktop binary builds provide linkage/build smoke only;
no graphical startup or corrected native keyboard execution occurred locally.
Run both separate-process scale-1 and scale-2 host commands in docs/build.md
with the complete unchanged p0c environment and retain stdout/stderr. The new
atomic Undo oracle has not yet been executed on the approved host.

Known worker Xvfb socket and hardware-access failures were not retried; no
permission widening was requested. The launcher owns the configured Development
Gate and it was not invoked by this Developer. Current host Integration and
independent T010 acceptance remain pending and unverified. The accepted P0c
subsets of AC-07/AC-09/AC-11/AC-12 remain subject to those checks; no full editor,
IME, performance, monitor/compositor colour or image/document undo acceptance
is claimed. Proposed disposition: review this draft and execute the two native
host runs before any independent acceptance or finalization.
