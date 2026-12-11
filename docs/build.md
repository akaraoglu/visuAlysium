# Native bootstrap build

The production workspace contains exactly four crates. Core uses SHA-256 for immutable blob identities;
formats owns native codecs and EXR, and GPU depends on core; desktop composes all three. The independent
`tests/acceptance` harness is excluded from this workspace and is tester-owned.
The binary is `visualysium`. P0b now supplies immutable source imports, CPU exposure and headless exports; editable transactions and tiled scheduling remain subsequent milestones.

## Toolchain and prerequisites

`rust-toolchain.toml` pins installed stable Rust **1.96.0**, edition 2021.
Observed compiler: `rustc 1.96.0 (ac68faa20 2026-05-25)`, x86_64 Linux,
LLVM 22.1.2. Install rustfmt, clippy and rust-src for this toolchain.
Cargo.lock records the complete dependency resolution; use `--locked`.

Native development packages must supply GTK >=4.14, libadwaita >=1.5,
LibRaw >=0.21.2, libheif >=1.17.6, GExiv2 >=0.14.2 and LittleCMS >=2.14. P0b also requires libtiff >=4.5 development headers and runtime.
Their transitive development/runtime dependencies must also be available.
The build requires `pkg-config`, a C++17 compiler, `ar`, and
`glib-compile-resources`; tests require Xvfb, xauth and working local display
sockets. No build script installs packages.

The native bridge build script invokes these system tools directly using
`std::process::Command`; it adds no Rust build dependency. `CXX` and `AR` can
select executable paths. This is a native Linux build, not a cross-compilation
configuration. Shell-quoted/escaped paths in pkg-config output are explicitly
rejected. LibRaw's `-fopenmp` metadata links `gomp`. LittleCMS 2.14's
`CMS_NO_REGISTER_KEYWORD` header switch supports C++17 without suppressing
compiler warnings. C++ bridge compilation uses `-Wall -Wextra -Werror`.

Selected direct Rust dependencies:

| Crate | Exact version | Features |
| --- | --- | --- |
| gtk4 | 0.9.7 | defaults off; `v4_14` |
| libadwaita | 0.7.2 | defaults off; `v1_5` |
| wgpu | 24.0.5 | defaults off; `wgsl`, `vulkan-portability` |
| exr | 1.73.0 | defaults off; direct HALF/FLOAT reader and FLOAT writer |
| sha2 | 0.10.8 | defaults off; typed immutable blob hashes |

GTK's features also enable the prerequisite older GTK APIs. The selected
libadwaita version uses gtk4 0.9, glib/gio 0.20. Vulkan/WGSL build support does not
prove adapter availability or compute execution.

## Supplied development environment

For this task only, the Lead supplied an extracted native sysroot and Cargo
cache. These transient locations are not embedded in manifests, resource paths,
RPATHs or runtime defaults. Set the following in the shell that runs each command:

```sh
export PKG_CONFIG_PATH=/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu/pkgconfig:/tmp/visualysium-native-sysroot/usr/share/pkgconfig
export LIBRARY_PATH=/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu
export LD_LIBRARY_PATH=/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu
export CARGO_HOME=/tmp/visualysium-cargo-cache
export CARGO_TARGET_DIR=/tmp/visualysium-cargo-target
export LIBHEIF_PLUGIN_PATH=/tmp/visualysium-reference-tools/usr/lib/x86_64-linux-gnu/libheif/plugins
export PATH=/tmp/visualysium-native-sysroot/usr/bin:$PATH
```

On an ordinary installed development system, use its normal package paths and
Cargo configuration instead. No HOME or CODEX_HOME change is needed.

## Focused verification and launch

Run from the repository root, in the explicit environment above:

```sh
rustc -Vv
pkg-config --modversion gtk4 libadwaita-1 libraw libheif gexiv2 lcms2
cargo metadata --no-deps --offline --format-version 1
cargo tree -p visualysium-core -e normal --locked --offline
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked --offline
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --lib --bins --locked --offline
cargo build -p visualysium-desktop --bin visualysium --locked --offline
xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo \
  cargo test -p visualysium-desktop --test desktop_smoke --locked --offline \
  -- --test-threads=1 --nocapture
cargo run -p visualysium-desktop --bin visualysium --locked --offline
```

Offline operation requires the complete locked cache. Initial offline resolution
failed on `arrayvec`; a normal registry attempt failed DNS. The cache became
available later in this attempt and Cargo resolved and built the workspace.
Do not treat an incomplete cache as a dependency incompatibility. A first online
fetch belongs on an authorized network surface.

The mandatory, discoverable `desktop_smoke` test initializes real GTK/libadwaita,
registers the application and its compiled stylesheet, activates the window,
waits for it to map, verifies its content and title, then closes it. It never
silently skips when a display is absent. Xvfb's display must actually accept
connections; `xvfb-run` returning control to the command does not prove that.
Current observed outcomes and the display restriction are in `feasibility.md`.

The launcher owns the configured Development Gate. These commands describe
Developer-focused checks; this assignment does not invoke the gate or the
independent integration harness.


## P0b focused pixel and headless commands

With the explicit environment above, from the work root:

```sh
cargo test -p visualysium-core -p visualysium-formats --lib --tests --locked --offline -- --nocapture
cargo clippy -p visualysium-core -p visualysium-formats --all-targets --locked --offline -- -D warnings
cargo run -p visualysium-formats --example headless_edit --locked --offline -- fixtures/images/ramp16.tiff /tmp/t007-headless-tiff.exr 1
cargo run -p visualysium-formats --example headless_edit --locked --offline -- fixtures/images/signed-float.exr /tmp/t007-headless-signed.exr 1
cargo tree -p visualysium-core -p visualysium-formats -e normal --locked --offline --prefix none
```

The RAW reference test compiles its Developer-owned direct LibRaw program with
`c++ -std=c++17` and `pkg-config --cflags --libs libraw`, then compares all
RGB16 samples for both immutable camera fixtures. The production RAW bridge
selects one OpenMP thread for deterministic X-Trans development and restores
the calling worker's prior setting; the independent reference runs with
`OMP_NUM_THREADS=1`. No user environment variable is required for this policy.
The colour reference similarly compiles against `pkg-config --cflags --libs lcms2`.
Tests require the real fixtures and plugins; missing inputs/plugins fail.

The root example is registered in the formats package so that the workspace
stays a four-crate workspace. Arguments are input, output EXR, exposure EV.
The output uses FLOAT channels, Rec.2020 chromaticities and straight alpha.
The example requires a new destination: checked `File::create_new` rejects existing
paths, including the input path, without truncating them. A failed export can still
leave a newly created destination; this remains stream export, not durable atomic
native saving. Use a fresh temporary directory for each smoke run.
See feasibility.md for exact successful rows and remaining codec/metadata scope.

## P0c compute and native presentation probes (T009)

The probe adds no dependency and keeps the four-crate workspace. Run these from
this work root. This shell function supplies the complete temporary native/Cargo
environment to **each** command; it is not an application default:

```sh
p0c() {
  env \
    PKG_CONFIG_PATH=/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu/pkgconfig:/tmp/visualysium-native-sysroot/usr/share/pkgconfig \
    LIBRARY_PATH=/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu \
    LD_LIBRARY_PATH=/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu \
    CARGO_HOME=/tmp/visualysium-cargo-cache \
    CARGO_TARGET_DIR=/tmp/visualysium-cargo-target \
    LIBHEIF_PLUGIN_PATH=/tmp/visualysium-reference-tools/usr/lib/x86_64-linux-gnu/libheif/plugins \
    PATH=/tmp/visualysium-native-sysroot/usr/bin:"$PATH" \
    "$@"
}
p0c cargo test -p visualysium-gpu -p visualysium-desktop --lib --test capabilities --locked --offline
p0c cargo clippy -p visualysium-gpu -p visualysium-desktop --all-targets --locked --offline -- -D warnings
p0c cargo test -p visualysium-desktop --test desktop_smoke --test presentation_probe --no-run --locked --offline
p0c cargo build -p visualysium-desktop --bin visualysium --locked --offline
```

The following **Lead host** commands require working hardware Vulkan and/or a
private Xvfb display. Do not repeat the known sandbox Xvfb socket failure and do
not run xdotool on the operator's display. `xvfb-run -a` starts an isolated server;
the explicit private-display marker is checked before GTK/clipboard/input access.
Keep each scale in a separate process. The comprehensive probe contains exactly
one GTK test; `--test-threads=1` alone does not provide GTK thread affinity.

```sh
p0c cargo run -p visualysium-gpu --example compute_probe --locked --offline -- --require-hardware
p0c xvfb-run -a -s '-screen 0 1280x1024x24' env GDK_BACKEND=x11 GSK_RENDERER=cairo GDK_SCALE=1 \
  cargo test -p visualysium-desktop --test desktop_smoke --locked --offline -- --nocapture
p0c xvfb-run -a -s '-screen 0 1280x1024x24' env GDK_BACKEND=x11 GSK_RENDERER=cairo GDK_SCALE=1 VISUALYSIUM_PRIVATE_DISPLAY=1 \
  cargo test -p visualysium-desktop --test presentation_probe --locked --offline -- --exact native_texture_async_clipboard_scale_and_text_focus --nocapture
p0c xvfb-run -a -s '-screen 0 1280x1024x24' env GDK_BACKEND=x11 GSK_RENDERER=cairo GDK_SCALE=2 VISUALYSIUM_PRIVATE_DISPLAY=1 \
  cargo test -p visualysium-desktop --test presentation_probe --locked --offline -- --exact native_texture_async_clipboard_scale_and_text_focus --nocapture
```

These are the att-003 corrected-source host commands, using the complete `p0c`
environment above. The revised native runtime result remains pending. Retain stderr as
well as stdout: the keyboard section records the initial `grab_focus` result,
GTK active/mapped/root-focus state before and after X11 focus, native focused-window
geometry, entry bounds and the first 16 captured key events. It then requests entry
focus after X11 focus and asserts that the active window's focused widget is the
entry or one of its descendants before typing. The capture observer returns
`Proceed`; the entry still handles the real XTest input. No operator-screen
coordinates or pointer injection are used.

Lead's att-002 scale-1 run confirmed active/mapped entry-owned focus, delivery of
all `abc123` keys, and successful typing, selection, copy and paste to
`abc123abc123`. Actual Ctrl+Z then yielded `""`, failing the former expectation
of `abc123`. Native shortcut ownership does not specify separate typing/paste
undo groups. The att-003 probe instead starts with an empty focused entry, types
one `x`, asserts `x`, sends actual Ctrl+Z and asserts empty. It then retains the
`abc123` typing, selection/copy/paste, Enter and Tab checks. No programmatic text
reset or timing-based undo grouping is used. Keep scale 2 as a separate required
run; it remains pending because Lead's sequential att-002 run stopped at scale 1.

Lead's earlier att-001 empty-after-typing result and identical private-D-Bus/
`GTK_IM_MODULE=simple` diagnostic remain historical observations. The successful
att-002 focus/input row bounds that old unchecked setup issue; its exact original
cause is still unproven. Neither establishes IBus as the cause.

`compute_probe` accepts only the optional `--require-hardware` flag. With it,
absence of a discrete/integrated Vulkan adapter fails. Without it, a software
adapter may execute but is explicitly reported as `hardware=false` and cannot
satisfy hardware acceptance. The native presentation probe also requires hardware
for its GPU-to-MemoryTexture row; it never substitutes CPU compute or skips it.
The GTK renderer may be Cairo while the independent wgpu workload uses Vulkan.

The compute diagnostic exposes adapter identity/backend/vendor/device/driver,
adapter and requested device limits, workload extent, f32 and padded RGBA transfer
bytes, domain-separated SHA-256 ContentHash values, measured absolute/relative and
premultiplied errors, exact-alpha assertion and elapsed microseconds. Timing includes
pipeline creation and transfers; it is not a throughput/performance acceptance result.
There is one pinned staging slot per diagnostic executor, unmapped before release.
The current final-display transfer is CPU core colour conversion followed by a real
RGBA8 GPU texture upload/copy/readback. GPU colour kernel families remain C2 work.

The native probe maps a real window, presents a transparency/colour ramp and an
imported TIFF through the existing formats/core CPU path, then presents actual
hardware readback bytes. It exercises delayed/newer/cancelled jobs, a three-job
mailbox limit shared by presenters for the same canvas, and main-loop responsiveness.
It renders the native canvas snapshot to a texture and checks the source's physical
pixel boundary at scales 1 and 2. It writes a provider to a PNG stream, reads exact
PNG MIME bytes through GDK Clipboard, and writes/reads texture fallback. A real entry
receives letters/numbers/Ctrl+A/C/V/Z/Enter/Tab via private-display XTest input.
No synthetic handler invocation is counted as keyboard evidence.

The diagnostic canvas is explicitly an sRGB SDR assumption. Xvfb is not a profiled
monitor or managed compositor. Active-monitor ICC discovery/application on X11,
proof against a second compositor transform, Wayland compositor ownership and
window-move colour epochs remain required environmental/display work; these probes
do not claim that acceptance. The shell adds no final editor controls, PNG16 paste,
layer undo, remapping, IME acceptance or external clipboard-owner workflow.
