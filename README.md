# visuAlysium

A fast, native Linux photo browser, viewer, comparator, and non-destructive image editor built with **Rust**, **GTK 4**, **libadwaita**, and a **32-bit float linear Rec.2020** imaging engine.

## Features

- **Folder Browser:** Explorer-style breadcrumbs, Places/Folders sidebar, Grid / List / Details views (`Ctrl+Scroll` zoom), filename filter, sorting (name, size, type, modified time), disk-backed thumbnail cache, and filmstrip navigation.
- **Fast Image Viewer:** Hardware-accelerated display, ICC colour management, EXIF orientation handling, fit / 100% / anchored pointer zoom, **Keep zoom & pan** toggle for comparing shots across a folder, live RGB/Luma histogram, and EXIF properties overlay.
- **Side-by-Side Comparison:** Select two images for linked or independent A/B zoom & pan, vertical/horizontal Wipe, and Hold-A inspection.
- **Non-Destructive Photo Editor:** Float linear Rec.2020 pipeline with optional GPU acceleration (`wgpu`/Vulkan), ordered adjustments (Tone, Colour, Detail, Levels, 12-channel Curves, Crop, Rotate/Flip/Straighten, Resize/Transform), Layers & Selections, full Undo/Redo, and native `.vlys` project saving.
- **10-Format Export (`Ctrl+E`):** Atomic file publication with overwrite protection (Fail / Unique Name / Replace confirmation) and ICC output profile embedding.

## Supported Formats

| Format | Browse & Thumbnails | View & Edit | Export | Notes |
| --- | :---: | :---: | :---: | --- |
| **JPEG** (`.jpg`, `.jpeg`) | Yes | Yes | Yes | Native `libjpeg-turbo` DCT-scaled fast decode; lossy export with alpha matte |
| **PNG** (`.png`) | Yes | Yes | Yes | 8/16-bit gray/RGB/RGBA, palette, embedded ICC |
| **TIFF** (`.tif`, `.tiff`) | Yes | Yes | Yes | Single-page 8/16-bit gray/RGB/RGBA, embedded ICC |
| **WebP** (`.webp`) | Yes | Yes | Yes | Still images (first frame for animated), ICC, lossy & lossless export |
| **BMP** (`.bmp`) | Yes | Yes | Yes | 1/4/8/16/24/32-bit (`BI_RGB`, `BI_BITFIELDS`, RLE8/RLE4); 24/32-bit export |
| **GIF** (`.gif`) | Yes | Yes | Yes | Still images (first frame); 256-colour GIF89a export |
| **JPEG XL** (`.jxl`) | Yes | Yes | Yes | Pure-Rust decode (`jxl-oxide`) & 8/16-bit lossless export (`zune-jpegxl`) |
| **OpenEXR** (`.exr`) | Yes | Yes | Yes | Linear float/half HDR |
| **HEIF / HEIC** (`.heif`, `.heic`) | Yes | Yes | Yes | Uses system `libheif` + codec plugins |
| **AVIF** (`.avif`) | Yes | Yes | Yes | Uses system `libheif` + AV1 codec plugins |
| **SVG** (`.svg`) | Yes | Yes | — | Sandboxed pure-Rust rasterization (`resvg` with system fonts; no external resource loading) |
| **Camera RAW** (`.dng`, `.cr2`, `.cr3`, `.nef`, `.arw`, `.raf`, `.orf`, `.rw2`, `.pef`, `.srw`) | Preview | Yes | — | Decoded via `LibRaw` |
| **Native Project** (`.vlys`) | Yes | Yes | Save (`Ctrl+S`) | Retains authoritative float sources and edit history |

## Installation (Ubuntu / Debian `.deb`)

Download the latest `.deb` from [Releases](https://github.com/akaraoglu/visualysium_rust/releases) and install with `apt` so runtime dependencies are resolved automatically:

```sh
sudo apt install ./visualysium_0.3.0_amd64.deb
```

Tested on **Ubuntu 24.04 LTS** and **Ubuntu 26.04**. For HEIF/AVIF decoding and encoding, install the recommended `libheif` codec plugins (`libheif-plugin-libde265`, `libheif-plugin-dav1d`, `libheif-plugin-x265`, `libheif-plugin-aomenc`).

## Building from Source

### System Dependencies (Ubuntu / Debian)

```sh
sudo apt install \
  build-essential pkg-config \
  libgtk-4-dev libadwaita-1-dev \
  libgexiv2-dev libraw-dev libheif-dev liblcms2-dev \
  libjpeg-turbo8-dev libpng-dev libtiff-dev libwebp-dev
```

Requires **Rust 1.96** (see `rust-toolchain.toml`).

### Build & Run

```sh
cargo build --release --locked
./target/release/visualysium
```

You can also pass a file or folder directly on the command line:

```sh
./target/release/visualysium /path/to/photo.jpg
./target/release/visualysium /path/to/folder/
```

### Build a `.deb` Package

```sh
/usr/bin/python3 scripts/build-deb.py
```

The resulting package is written to `dist/visualysium_<version>_<arch>.deb`.

### Running Tests

```sh
cargo test --workspace --lib -- --test-threads=1
cargo test -p visualysium-formats -- --test-threads=1
```

## Keyboard Shortcuts

| Context | Shortcut | Action |
| --- | --- | --- |
| Global | `Ctrl+O` / `Ctrl+Shift+O` | Open file / Open folder |
| Global | `Ctrl+K` / `F1` | Command search / Keyboard shortcuts |
| Global | `Ctrl+E` / `Ctrl+S` | Export / Save `.vlys` project |
| Browser | `Ctrl+L` / `Alt+Left` / `Alt+Right` | Edit path / Back / Forward |
| Browser | `Ctrl+Scroll` | Zoom between Grid, List, and Details views |
| Viewer | `Left` / `Right`, `Esc` | Previous / Next image, return to Browser |
| Viewer / Editor | `Ctrl+0` / `Ctrl+1` / `Scroll` | Fit to window / 100% / Zoom at pointer |

## Workspace Layout

- `crates/visualysium-core` — Float linear Rec.2020 document engine, history, resource limits, compositor, and operations.
- `crates/visualysium-formats` — Image decoders, encoders, ICC/EXIF handling, thumbnail generation, and `.vlys` project serialization.
- `crates/visualysium-gpu` — Optional `wgpu`/Vulkan compute rendering backend.
- `crates/visualysium-desktop` — GTK 4 / libadwaita desktop application (Browser, Viewer, Comparison, Photo Editor).
- `packaging/linux` — `.desktop` launcher entry and Linux packaging assets.
- `docs/licenses` — Locked Cargo crate license inventory and native library notices.

## License

visuAlysium is licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See [`LICENSE.md`](LICENSE.md) and [`docs/licenses/README.md`](docs/licenses/README.md) for third-party dependency notices.
