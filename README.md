<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="crates/visualysium-desktop/resources/brand/main_logo_black.png">
  <source media="(prefers-color-scheme: light)" srcset="crates/visualysium-desktop/resources/brand/main_logo.png">
  <img alt="visuAlysium" src="crates/visualysium-desktop/resources/brand/main_logo_black.png" width="640">
</picture>

### Instant photo browsing, pixel-peeping comparison, and 32-bit float non-destructive editing — native on Linux.

[![Version](https://img.shields.io/badge/release-v0.3.0-f97316?style=flat-square)](https://github.com/akaraoglu/visuAlysium/releases/tag/v0.3.0)
[![Platform](https://img.shields.io/badge/Linux-Ubuntu%2024.04%20%7C%2026.04-2563eb?style=flat-square)](#installation-ubuntu--debian-deb)
[![Stack](https://img.shields.io/badge/Rust-GTK%204%20%2B%20Vulkan-111827?style=flat-square)](#built-for-speed)
[![Package Size](https://img.shields.io/badge/.deb-5.4%20MiB-16a34a?style=flat-square)](#installation-ubuntu--debian-deb)
[![License](https://img.shields.io/badge/license-GPL--3.0--only-6b7280?style=flat-square)](LICENSE.md)

[**Website**](https://akaraoglu.github.io/visuAlysium/) · [**Download v0.3.0 (`.deb`)**](https://github.com/akaraoglu/visuAlysium/releases/tag/v0.3.0) · [**Features**](#tour) · [**Speed & Architecture**](#built-for-speed) · [**Supported Formats**](#supported-formats) · [**Build from Source**](#building-from-source)

</div>

---

**visuAlysium** is a native Linux photography workstation written from the ground up in **Rust**, **GTK 4**, and **libadwaita** — combining an ultra-fast folder browser, a colour-managed 50–100 MP image viewer, a linked A/B photo comparator, and a **32-bit float linear Rec.2020** non-destructive editor in a single **5.4 MiB** package.

No Electron. No browser engine. No background catalog daemon. Just open a folder or photo and go.

---

## Built for Speed

Every stage of visuAlysium is engineered to stay responsive under tens of thousands of files and high-megapixel cameras:

| Pipeline Stage | How visuAlysium Stays Fast |
| --- | --- |
| **Native Footprint** | Single compiled Rust + GTK 4 binary (**5.4 MiB `.deb`**) — instant launch with zero web-runtime overhead. |
| **Massive-Folder Browsing** | `O(1)` virtualized list model, live scroll scheduling, zero-relayout tile painting, center-first lookahead prefetch, **2,048-slot / 224 MiB RAM** thumbnail cache, and async write-behind disk cache. |
| **50–100 MP Viewing** | `libjpeg-turbo` DCT-scaled decoding, EXIF fast path, background `WarmFit` neighbor prefetch, and **atomic zoomed-detail switching** so flipping between zoomed shots with **Keep zoom & pan** stays sharp and flicker-free. |
| **Colour-Accurate Imaging** | Single-pass post-downscale LittleCMS ICC transforms for viewing; streaming parallel row-strip ICC conversion for full-resolution edits. |
| **32-Bit Float Engine** | Linear Rec.2020 compositor with parallel tile staging, optional **Vulkan (`wgpu`) GPU compute**, and strict bounded memory budgets that keep RAM under control. |

---

## Tour

### Browse Massive Folders Effortlessly

<p align="center">
  <img src="docs/screenshots/browser.png" alt="visuAlysium Folder Browser showing Grid view, Favorites, Folders sidebar, and live Preview" width="100%">
</p>

- **Explorer-grade navigation** — breadcrumbs, inline path editing (`Ctrl+L`), Favorites & Folders sidebar, live Preview pane, instant filename filter, and sorting by name, size, type, or date.
- **Fluid density switching** — smoothly zoom between **Grid**, **List**, and **Details** views with `Ctrl+Scroll` or the bottom slider.
- **12 formats out of the box** — JPEG, PNG, TIFF, WebP, BMP, GIF, JPEG XL, OpenEXR, HEIF/HEIC, AVIF, SVG, and Camera RAW previews.

---

### Colour-Managed Viewer Built for High-Megapixel Shots

<p align="center">
  <img src="docs/screenshots/viewer.png" alt="visuAlysium Image Viewer with Keep zoom & pan, live RGB/Luma Histogram, and Filmstrip" width="100%">
</p>

- **Keep zoom & pan** — lock your 100%+ crop on a subject's eyes or detail area and step across shots in a burst with atomic full-resolution updates.
- **Live telemetry on demand** — toggle floating **RGB / Luma Histogram**, **EXIF metadata**, **Smoothing**, and the resizable **Filmstrip** without leaving your photo.
- **Accurate colour** — embedded ICC profile management and automatic EXIF orientation handling.

---

### Side-by-Side A/B Comparison

<p align="center">
  <img src="docs/screenshots/compare.png" alt="visuAlysium Side-by-Side Comparison with linked zoom/pan, directional overlay buttons, and A/B filmstrip badges" width="100%">
</p>

- **Linked or independent views** — pan and zoom 2–4 shots simultaneously at pixel-accurate 100% scale to pick the sharpest frame or best grade.
- **Directional overlay (`R → L` / `L → R`)** — superimpose one frame over another with adjustable opacity to spot micro-shifts, focus differences, or colour grades immediately.
- **Seamless Filmstrip switching** — select multiple thumbnails directly from the bottom Filmstrip (`A`, `B`, `C`, `D` badges) to compare in place.

---

### 32-Bit Float Non-Destructive Photo Editor

<p align="center">
  <img src="docs/screenshots/editor.png" alt="visuAlysium Non-Destructive Photo Editor showing Light, Tone Range, Levels controls, floating Histogram, and Filmstrip" width="100%">
</p>

- **Studio-grade adjustments** — Exposure, Brightness, Contrast, Gamma, Shadows/Highlights/Blacks/Whites, Levels, **12-channel Curves**, Colour/Temperature, Detail, and Effects computed in **32-bit float linear Rec.2020**.
- **Precision geometry** — interactive Crop with composition guides, lossless 90° Rotate/Flip, live-rotating horizon Straighten, Lanczos3 Resize, and Perspective/Keystone transform.
- **Before / After & full history** — split-wipe or hold-`\` Before/After inspection, full Undo/Redo timeline, native `.vlys` project files, and **10-format atomic Export (`Ctrl+E`)** with ICC embedding and overwrite protection.

---

## Supported Formats

| Format | Browse & Thumbnails | View & Edit | Export (`Ctrl+E`) | Highlights |
| --- | :---: | :---: | :---: | --- |
| **JPEG** (`.jpg`, `.jpeg`) | Yes | Yes | Yes | `libjpeg-turbo` DCT-scaled fast decode; lossy export with alpha matte |
| **PNG** (`.png`) | Yes | Yes | Yes | 8/16-bit gray/RGB/RGBA, palette, embedded ICC |
| **TIFF** (`.tif`, `.tiff`) | Yes | Yes | Yes | Single-page 8/16-bit gray/RGB/RGBA, embedded ICC |
| **WebP** (`.webp`) | Yes | Yes | Yes | Still images, ICC, lossy & lossless export |
| **BMP** (`.bmp`) | Yes | Yes | Yes | 1/4/8/16/24/32-bit (`BI_RGB`, `BI_BITFIELDS`, RLE); 24/32-bit export |
| **GIF** (`.gif`) | Yes | Yes | Yes | Still images (first frame); 256-colour GIF89a export |
| **JPEG XL** (`.jxl`) | Yes | Yes | Yes | Pure-Rust decode (`jxl-oxide`) & 8/16-bit lossless export (`zune-jpegxl`) |
| **OpenEXR** (`.exr`) | Yes | Yes | Yes | Linear float / half HDR |
| **HEIF / HEIC** (`.heif`, `.heic`) | Yes | Yes | Yes | System `libheif` + codec plugins |
| **AVIF** (`.avif`) | Yes | Yes | Yes | System `libheif` + AV1 codec plugins |
| **SVG** (`.svg`) | Yes | Yes | — | Sandboxed pure-Rust rasterization (`resvg`, no external fetches) |
| **Camera RAW** (`.dng`, `.cr2`, `.cr3`, `.nef`, `.arw`, `.raf`, `.orf`, `.rw2`, `.pef`, `.srw`) | Preview | Yes | — | Decoded via `LibRaw` |
| **Native Project** (`.vlys`) | Yes | Yes | Save (`Ctrl+S`) | Authoritative float sources & full non-destructive history |

---

## Installation (Ubuntu / Debian `.deb`)

Download **`visualysium_0.3.0_amd64.deb`** from the [**v0.3.0 Release**](https://github.com/akaraoglu/visuAlysium/releases/tag/v0.3.0) and install with `apt` so runtime libraries are resolved automatically:

```sh
sudo apt install ./visualysium_0.3.0_amd64.deb
```

- Verified on **Ubuntu 24.04 LTS** and **Ubuntu 26.04** (`amd64`).
- Optional HEIF/AVIF plugins: `libheif-plugin-libde265`, `libheif-plugin-dav1d`, `libheif-plugin-x265`, `libheif-plugin-aomenc`.

---

## Essential Shortcuts

| Context | Shortcut | Action |
| --- | --- | --- |
| Global | `Ctrl+O` / `Ctrl+Shift+O` | Open file / Open folder |
| Global | `Ctrl+K` / `F1` | Command search / Keyboard shortcuts |
| Global | `Ctrl+E` / `Ctrl+S` | Export image / Save `.vlys` project |
| Browser | `Ctrl+L` / `Alt+Left` / `Alt+Right` | Edit location / Back / Forward |
| Browser | `Ctrl+Scroll` / `P` | Zoom Grid ↔ List ↔ Details / Compare selected |
| Viewer | `Left` / `Right` / `Esc` | Previous / Next photo / Return to Browser |
| Viewer / Editor | `Ctrl+0` / `Ctrl+1` / `Scroll` | Fit to window / 100% / Pointer-anchored zoom |
| Viewer / Editor | `F9` / `\` | Toggle Filmstrip / Hold Before in Editor |

---

## Building from Source

### System Dependencies (Ubuntu / Debian)

```sh
sudo apt install \
  build-essential pkg-config \
  libgtk-4-dev libadwaita-1-dev \
  libgexiv2-dev libraw-dev libheif-dev liblcms2-dev \
  libjpeg-turbo8-dev libpng-dev libtiff-dev libwebp-dev
```

Requires **Rust 1.96** (pinned in `rust-toolchain.toml`).

### Build & Run

```sh
cargo build --release --locked
./target/release/visualysium
```

Pass a photo or folder directly to launch right into it:

```sh
./target/release/visualysium /path/to/photo.jpg
./target/release/visualysium /path/to/folder/
```

### Package a `.deb` & Run Tests

```sh
# Build dist/visualysium_<version>_<arch>.deb
/usr/bin/python3 scripts/build-deb.py

# Run test suites
cargo test --workspace --lib -- --test-threads=1
cargo test -p visualysium-formats -- --test-threads=1
```

## Workspace Architecture

- **`crates/visualysium-core`** — 32-bit float linear Rec.2020 document engine, history, resource budgets, compositor, and image operations.
- **`crates/visualysium-formats`** — Image decoders, encoders, ICC/EXIF handling, thumbnail generation, and `.vlys` serialization.
- **`crates/visualysium-gpu`** — Optional `wgpu` / Vulkan compute rendering backend.
- **`crates/visualysium-desktop`** — Native GTK 4 / libadwaita desktop app (Browser, Viewer, Comparison, Photo Editor).
- **`packaging/linux`** — `.desktop` launcher entry and Linux packaging assets.
- **`docs/licenses`** — Locked Cargo dependency license inventory and native library notices.

## License

visuAlysium is free and open-source software licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See [`LICENSE.md`](LICENSE.md) and [`docs/licenses/README.md`](docs/licenses/README.md) for third-party dependency notices.

