# License and Third-Party Notices

Visualysium is licensed under the **GNU General Public License v3.0 only**
(`GPL-3.0-only`); the complete license text is in `LICENSE.md` at the
repository root.

## Rust Dependencies

`cargo-inventory.md` lists every locked Rust crate and its declared SPDX
license identifier generated from `cargo metadata --locked --offline` for the
Linux dependency graph. All 216 locked crates use permissive open-source
licenses compatible with `GPL-3.0-only` (including `exr`, `gif`, `jxl-oxide`,
`zune-jpegxl`, `resvg`/`usvg`, `png`, `wgpu`, and `gtk4-rs`/`libadwaita`).

## Dynamically Linked Native Libraries

The Visualysium Linux executable links the following system libraries
dynamically (no native binaries are bundled in the source tree or `.deb`
package). Their Debian copyright notices are preserved in this directory:

- **GTK 4** (`libgtk-4-dev-copyright.txt`, `gtk4-LICENSE.txt`, `gtk4-COPYRIGHT.txt`) — LGPL-2.1+
- **libadwaita** (`libadwaita-1-dev-copyright.txt`) — LGPL-2.1+
- **GExiv2** (`libgexiv2-dev-copyright.txt`) — GPL-2.0+
- **LibRaw** (`libraw-dev-copyright.txt`) — LGPL-2.1 / CDDL-1.0
- **libheif** (`libheif-dev-copyright.txt`) — LGPL-3.0+ (optional runtime codec plugins such as `libde265`, `dav1d`, `x265`, `aom` remain separate system packages)
- **Little CMS 2** (`liblcms2-dev-copyright.txt`) — MIT
- **libjpeg-turbo** (`libjpeg-turbo8-dev-copyright.txt`) — IJG / BSD-3-Clause / Zlib
- **libpng** (`libpng-dev-copyright.txt`) — Libpng
- **libtiff** (`libtiff-dev-copyright.txt`) — libtiff (BSD-like)
- **libwebp / libwebpdemux** (`libwebp-dev-copyright.txt`) — BSD-3-Clause

Because Visualysium links GPL-2.0+ `libgexiv2` and is licensed under
`GPL-3.0-only`, binary distributions (such as `.deb` releases) must be
accompanied by the corresponding complete source code under `GPL-3.0-only`.
