# Independent acceptance harness

This test-only Cargo package has its own workspace and lockfile. Production
retains four members. Default tests consume the public core/formats libraries,
serde_json for the fixture manifest, and sha2 for immutable file integrity.
The optional `native` feature consumes the existing desktop/GPU public libraries
and pinned GTK/libadwaita bindings.

From the repository root in the supplied T006 development environment:

```sh
export CARGO_HOME=/tmp/visualysium-cargo-cache
export CARGO_TARGET_DIR=/tmp/visualysium-cargo-target
export PKG_CONFIG_PATH=/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu/pkgconfig:/tmp/visualysium-native-sysroot/usr/share/pkgconfig
export LIBRARY_PATH=/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu
export LD_LIBRARY_PATH=/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu
export LIBHEIF_PLUGIN_PATH=/tmp/visualysium-reference-tools/usr/lib/x86_64-linux-gnu/libheif/plugins
cargo test --manifest-path tests/acceptance/Cargo.toml --locked --offline -- --test-threads=1
cargo fmt --manifest-path tests/acceptance/Cargo.toml -- --check
cargo clippy --manifest-path tests/acceptance/Cargo.toml --all-targets --locked --offline -- -D warnings
```

These `/tmp` paths are supplied local resources, not installation defaults.
The launcher owns the configured Integration Gate, including Development and
the mandatory real `desktop_smoke` on its approved `lead_host` surface.
This package does not skip or replace that test.

`tests/fixtures.rs` requires all ten baseline files; missing inputs fail.
It verifies regular files, unique manifest rows, byte lengths, SHA-256,
licensing and reference provenance. The camera hashes are independently pinned
to the catalogue values supplied by Lead. The TIFF parser checks actual
16-bit straight-alpha samples against a mathematical formula, including
512 distinct red codes and samples off the 8-bit grid. The EXR parser checks
FLOAT channels, scanline dimensions, negative/above-one RGB and fractional
alpha against binary-exact fractions. Other headers and their recorded
independent reference properties are checked under the manifest's file hashes.
These parsers cover these controlled fixtures only.

`tests/bootstrap.rs` exercises real native header opens using both camera
originals, HEIC/AVIF and PNG/TIFF, the input/core budget boundary, native
error identity and a successful open after failure, profile round trips,
four production members and headless dependency isolation. Header success
and runtime codec registrations are never treated as pixel decode evidence.
The original bootstrap claims remain header-only; P0b pixel checks are described below.

`prepare_fixtures.py` is the explicit original intake recipe, not a test or
automatic golden updater. It refuses to overwrite a frozen manifest.
To inspect a new reproduction, supply `--output-root /tmp/<fresh-directory>`.
It expects the exact Lead-provided camera cache and reference tools named in
the handoff, plus `/tmp/t006-reference-raw` compiled from `reference_raw.cpp`:

```sh
c++ -std=c++17 -Wall -Wextra -Werror \
  tests/acceptance/reference_raw.cpp $(pkg-config --cflags --libs libraw) \
  -o /tmp/t006-reference-raw
```

The C++ inspector opens and unpacks the original CFA mosaic through direct
LibRaw. It does not develop RGB pixels. The recipe independently encodes
TIFF16/PNG16 and FLOAT EXR with ffmpeg, decodes and compares every reference
sample byte, creates real 10-bit HEIC/AVIF with libheif reference tools,
and verifies actual reference decode and dimensions. HEIC/AVIF are lossy
derivatives, not exact-pixel goldens. It directly creates/reopens a linear
Rec.2020 ICC profile with LittleCMS and preserves an installed DejaVu font
with its complete installed copyright. Generated fixture pixels/profile are
offered under CC0-1.0 as recorded in the manifest.

`intake-observations.json` retains exact reference argv and outputs;
`evidence/focused-checks.json` retains exact focused verification argv,
explicit environment, timestamps, exit codes and stdout/stderr.
`../../results/T006-integration.md` (from repository root:
`results/T006-integration.md`) describes requirement-backed assertions,
coverage and unresolved host/future-feature evidence.

Regenerating a container or ICC profile may change timestamps or encoder
bytes. Keep the current immutable input hashes; a new intake requires review
and new provenance, never an expectation change to make faulty output pass.


## T008 P0b pixel checks

Run `python3 tests/acceptance/run_pixels.py` from the work root. This is a focused
worker check, not the configured Integration Gate. It records the explicit
native/Cargo environment, exact argv, timestamps, exit status and output in
`evidence/T008-focused.json`. It builds the real documented headless example,
runs `pixels`, then the existing bootstrap/fixture tests, formatting and harness
Clippy. The launcher still owns the configured gate and real GTK smoke.

`tests/pixels.rs` consumes the published core/formats API. `reference_pixels.cpp`
is separately compiled by the tests using pkg-config; no product bridge is linked.
It develops actual camera originals with explicit LibRaw settings, decodes real
HEIF samples and calls LittleCMS directly with identical serialized ICC profiles.
The test oracle derives its Rec.709-to-Rec.2020 matrix from xy chromaticities,
rather than calling product conversion functions. TIFF samples use the frozen
formula. FLOAT EXR exports and the actual example output are inspected through
ffmpeg. Original blobs are reopened and independently SHA-256 hashed with the
`original-v1` typed prefix. The API 0.2 normalized sources use indexed VLYSTILE
blobs: each exact 16-byte header and valid f32LE payload is independently checked
and hashed over the complete tile bytes.

`reference_encode.py` writes new temporary mathematical PNG16 inputs whose high
bits contain the exact requested 8/10-bit encoder codes; it never modifies the
frozen PNG. It independently invokes the libheif CLI, then the direct decoder.
All decoded product export codes must equal this independent output. The large
RGB loss from the native encoder's YCbCr/chroma path is separately measured;
matching that path does not establish lossless RGB or general export fidelity.
The initial unsupported RGB-error cutoff and mismatched ICC profile experiment
are retained in the command evidence and explained in `results/T008-integration.md`.

All runtime inputs, encoded files, ICC profiles, observations and compiled
references live in a fresh private OS temporary directory outside the work root.
The Rust tests allocate a mode-0700 directory using `std::env::temp_dir` and
exclusive `create_dir`; each test process owns a different directory. When run
directly through Cargo, this directory is printed with `--nocapture` and retained
for diagnosis in OS temporary storage. The explicit focused runner uses Python's
`TemporaryDirectory` and cleans up its owned directory after capturing evidence.
It passes `VISUALYSIUM_TEST_RUN_DIR` (the private parent) and
`VISUALYSIUM_REFERENCE_BINARY` explicitly to Cargo; each Rust process creates
its own private child and passes `--run-dir`, `--reference-binary` and `--output`
to `reference_encode.py`. Without these arguments the reference script allocates
and cleans its own temporary directory and compiles its own decoder. Its default
JSON output stays there; it cannot write checked evidence. A temporary root
inside the work root is rejected.

Only the explicitly invoked `run_pixels.py` captures checked command/reference
evidence after checks. Cargo tests never update `evidence/`. Use
`python3 tests/acceptance/run_pixels.py --quick` to run the eight affected TIFF,
ICC, encoder and actual-example cases, plus bootstrap/fixtures, formatting and
warnings-denied Clippy, while reusing the prior expensive camera evidence.
The runner appends prior command/reference evidence rather than replacing it.
Add `--check-isolation` to also exercise two concurrent direct Cargo processes
without the runner's runtime environment overrides and a standalone
`reference_encode.py` invocation with all defaults. The runner records their
exact commands/output, private directory identities and permissions, and a
bounded before/after comparison of historical `tmp` files and checked evidence
in `evidence/T008-isolation.json`. This focused observation does not replace the
launcher's full verification-manifest check. Source fingerprints are appended
after checks while preserving prior fingerprints.
Historical files in `tests/acceptance/tmp` are left untouched; ignoring that
directory does not exclude it from the Integration verification manifest.

No persisted oracle is copied from product output, and no fixture bytes or
manifest values are regenerated. Separate runs can execute concurrently without
sharing controlled filenames; the documented gate still runs tests serially.
Tests compile their native oracle on a clean checkout;
the documented runner builds the example first. A real 10-bit reference-encoded
AVIF tagged transfer=15 exercises that public import branch, but does not prove
real 12-bit/HDR codec coverage. See the T008 report for exact scoped results and
remaining acceptance rows.

## T010 hardware and native bridge

The required `native_bridge` target has one GTK case per process. It requires
hardware Vulkan and fails when hardware, display, XTest, clipboard or framebuffer
tools are unavailable. Its two display-free contract cases are also separately
runnable as `bridge_contract`. Default headless consumption does not enable GTK.
No existing numerical assertions, frozen inputs or goldens were changed.

Use the complete environment above and add the extracted native binaries:

```sh
export PATH=/tmp/visualysium-native-sysroot/usr/bin:$PATH
PYTHONDONTWRITEBYTECODE=1 python3 tests/acceptance/test_native_session.py -v
cargo test --manifest-path tests/acceptance/Cargo.toml --features native \
  --test bridge_contract --locked --offline -- --nocapture
cargo test --manifest-path tests/acceptance/Cargo.toml --features native \
  --test native_bridge --no-run --locked --offline
cargo clippy --manifest-path tests/acceptance/Cargo.toml --features native \
  --all-targets --locked --offline -- -D warnings
```

Only on the Lead host, with actual hardware/device access and local display sockets:

```sh
cargo build -p visualysium-desktop --bin visualysium --locked --offline
cargo run -p visualysium-gpu --example compute_probe --locked --offline -- --require-hardware
python3 tests/acceptance/native_session.py --scale 1 -- \
  cargo test --manifest-path tests/acceptance/Cargo.toml --features native \
  --test native_bridge --locked --offline -- --test-threads=1 --nocapture
python3 tests/acceptance/native_session.py --scale 2 -- \
  cargo test --manifest-path tests/acceptance/Cargo.toml --features native \
  --test native_bridge --locked --offline -- --test-threads=1 --nocapture
```

The configured launcher Integration Gate explicitly runs the last two native
targets at both scales (without `--nocapture`), standalone strict compute,
default headless suites and native-feature Clippy, after Development. The worker
does not launch that gate. The `--nocapture` invocations above are separate
evidence/diagnostic invocations; they do not write checked results.

`native_session.py --scale 1|2 -- COMMAND ARG...` uses standard dbus-run-session
and xvfb-run, screen 3840x2160x24, private mode-0700 runtime/config/cache/state/data
directories under `/tmp`, and the exact native environment from the handoff.
It preserves HOME/RUSTUP_HOME, removes inherited display/session and GTK module
overrides, returns command failure and cleans its owned XDG environment.
It does not parse application output or manage editor actions.

After the private bus exits, an autostarted document portal can leave a
disconnected FUSE mount at the owned runtime directory's `doc` path. The wrapper
reads `/proc/self/mountinfo` without touching that mount. It permits unprivileged
`fusermount3 -u` (or `fusermount -u`) only for a newly observed `fuse.portal`
mount with source `portal` and the current UID at that exact owned path.
It checks again that no mount remains under the private root before recursive
cleanup, including when unmount fails: the portal may concurrently remove its
mount. A failed unmount permits cleanup only when that fresh mount-table read
positively establishes absence of every mount under the owned root. Residual
mounts and mount-table read errors still fail without recursive traversal; there
is no retry loop or assumption based on the unmount error text.
Any other mount, unavailable tool or failed cleanup produces a visible
error and a nonzero status; an already failed child's exit status is preserved.
The retained private path is printed for diagnosis. No historical private root
or operator mount is cleaned. Both real portal teardown and native runtime still
require the launcher host gate; fake tools and mount observations prove logic only.

Native tools include `xauth`, `Xvfb`, `xdotool` and `xwd` (`x11-apps` on Ubuntu).
`xwd` captures the actual private server framebuffer. The independent parser
checks the TrueColor/ZPixmap layout and channel masks; it does not call the
product's extent helper or compare a helper with itself. XWD dimensions are
checked exactly against the measured GdkSurface extent multiplied by the
required scale. GTK decorations can make that surface larger than the window
widget allocation. The oracle adds the reported logical native offset from
`NativeExt::surface_transform()` to the canvas origin in window-widget
coordinates, then multiplies by scale to locate the physical XWD origin.
GTK 4.14.5 `gtk_native_update_opaque_region` in `gtk/gtknative.c` adds
`native_x/native_y` to widget rectangles before passing them to GdkSurface
(GNOME/gtk commit `0dab41a33db7faad2335a76a96c9180645ca1fc3`,
blob `7eab6c02cf64e04036a5f87a06d96f5cb112f2e6`).
The API comment's surface-to-widget wording led to the incorrect subtraction
in att-004. The Lead's independent raw XWD comparison supports addition for
that observed session; full current scale1/2 acceptance remains required.
No decoration margin is assumed. The display-free regression covers signed
and fractional offsets at both scales, but proves arithmetic only; raw XWD
comparisons supply the independent sign and physical-pixel evidence:

```sh
cargo test --manifest-path tests/acceptance/Cargo.toml --features native \
  --test native_bridge --locked --offline -- \
  --exact native_surface_offset_is_added_before_physical_scaling --nocapture
```

Native checks compare
all physical source pixels against premultiplied RGBA composited onto the
specified checker, and check outside the physical source boundary at both scales.
Source conversion allows one RGB code as specified by numerics.md; framebuffer
composition allows two codes for the additional 8-bit checker/alpha rounding.
Alpha is exact in backing bytes and source PNG streams.

The GPU oracle derives signed input samples and exact +1-EV float hashes for all
five extents independently of OperationKind and ContentHash. The last returned
RGBA frame is SHA-256 checked against the reported readback hash and compared
with a conversion derived from the approved D65/Rec.2020/sRGB primaries and IEC
transfer curve. The small public probe exposes only the final byte frame;
earlier byte hashes and staging ownership also require the documented source
dataflow audit, not an assertion that raw earlier frames were exposed.

The native case launches the actual built main entry point before registering
the test application, inspects its mapped window/canvas, then uses public APIs
for ramp/TIFF/hardware and padded RGBA presentation, deterministic
newer/stale/cancelled mailbox work, three-job backpressure, failure recovery,
main-context responsiveness, same-process PNG stream/clipboard and texture
fallback, and real entry letters/numbers/Ctrl+A/C/V/Z/Enter/Tab. A single native
`x` edit gives the exact Undo oracle; GTK paste grouping is not assumed.

Each run retains XWD screenshots, source RGBA, attribution JSON and the hardware
report in a fresh mode-0700 `/tmp/visualysium-t010-*` directory, printed by
`--nocapture`. Each source capture is saved before extent, origin or pixel
comparisons, with widget/surface extents, surface scale, reported native offset,
explicit origin transform, GTK runtime version, canvas bounds, physical origin
and source/framebuffer/oracle hashes.
Its JSON explicitly identifies the capture phase; file existence does not mean
the comparisons passed. Entrypoint XWD and binary-attributed JSON are also saved
before its unchanged exact 1280x800-times-scale and coloured-content checks.
Gate runs never rewrite checked evidence. After an explicit
evidence invocation, Lead may review/copy selected observations into
`results/T010-evidence/` and attribute them to that host/run. Successful libtest
output is otherwise captured by Cargo. These private displays use Cairo,
simple IM and an approximate sRGB assumption. They do not prove physical-monitor
ICC, a managed Wayland compositor, real IME, external-owner clipboard,
PNG16 editor paste/layer Undo, full editor design or GPU performance.


## T012 document and tile-engine foundation

The package consumes the coordinated public 0.2.0 API. Imports enter through
`Document::new`; typed revisioned edits produce sealed snapshots. Packed codec
and display data use `LinearFrame`; internal 256×256 padded data use `LinearTile`.
The previous mathematical/native oracles and immutable fixture identities remain.

`foundation` contains 23 document/storage/numerical contract cases, including a real
100MP tilewise layered workload with one explicit 12 MiB shared CPU pool and
exact retained tile hashes and charged project-capture retention. `foundation_backend`
contains 12 typed-plan, independent backend, cache, fault, priority, admission and
job-lifetime cases. `foundation_formats` contains four explicit native-buffer,
importer cancellation and profile ownership cases. Backend formula tests
consume the actual public dependencies and never call the production CPU task
evaluator. Concurrency tests use channels to establish scheduling boundaries.
The default package has 62 cases, preserving all 54 prior cases and their oracles,
including all bootstrap/fixture/pixel checks and the real TIFF headless example.
`LinearFrame::with_reservation` is fallible; consumers must handle its `Result`.
The correction regressions cover immutable allocation guards, retained structural
capacity, complete typed project capture/reconstruction, timestamped canonical
history, output admission, rejected backend owners, saturated public import
cancellation and cloned profile owners.

Backend fixtures use explicit isolated session pools so unrelated retained data
cannot satisfy the pre-dispatch peak-reservation oracle. The att-002 draft
records the historical CPU admission product failure in
`results/T012-evidence/att002-product-defect.md`. Independent att-003 retesting
of the att-007 Core correction passed all 12 backend cases first, then the full
unfiltered 62-case headless package, including actual 100MP capture/final release
and both real camera references. The direct dispatch counter is zero for the
1 KiB CPU budget, and all four preserved peak-reservation/formula/cache cases
pass without a backend-worker panic. No test or fixture changed in att-003.
See `results/T012-evidence/att003-focused.json` and `results/T012-integration.md`.
Current strict hardware and real native 1×/2× acceptance still require the
launcher-owned host Integration Gate.

Build the actual headless example before the pixel executable tests, using the
complete `docs/build.md` environment and `PYTHONDONTWRITEBYTECODE=1`:

```sh
cargo build -p visualysium-formats --example headless_edit --locked --offline
cargo test --manifest-path tests/acceptance/Cargo.toml --locked --offline -- --test-threads=1 --nocapture
```

Detailed T012 commands, input identities, test-setup failures and corrected reruns
are explicitly captured under `results/T012-evidence/`; Cargo never rewrites
those records. `results/T012-integration.md` describes the independent draft and
its criterion boundaries. The configured Integration Gate remains launcher-owned
on `lead_host`. Native compilation and display-free contract tests do not replace
the required actual hardware/framebuffer/input/clipboard runs at scales 1 and 2.
