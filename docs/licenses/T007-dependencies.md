# T007 dependency notices and source provenance

New Rust dependencies are exr 1.73.0 (BSD-3-Clause) and sha2 0.10.8
(MIT OR Apache-2.0). Their exact transitive versions and registry checksums
are in Cargo.lock. exr defaults are disabled and read/write uses its direct
HALF/FLOAT API; sha2 defaults are disabled and hashes typed blob content.
exr has a declared Rust 1.61 minimum; actual checks use Rust 1.96.0.

Version-matched primary source and license files inspected in this environment:

- `/tmp/visualysium-cargo-cache/registry/src/index.crates.io-1949cf8c6b5b557f/exr-1.73.0/Cargo.toml`
- Same exr directory: `src/meta/attribute.rs`, `src/meta/header.rs`,
  `src/image/read/image.rs`, `src/image/write/mod.rs`, and package license.
- `/tmp/visualysium-cargo-cache/registry/src/index.crates.io-1949cf8c6b5b557f/sha2-0.10.8/Cargo.toml`
  and package MIT/Apache license texts.
- `/usr/include/x86_64-linux-gnu/tiffio.h`, installed libtiff 4.5.1;
  `/usr/share/doc/libtiff-dev/copyright` supplies the installed copyright/license notice.
- Existing native baseline declarations under the supplied sysroot:
  `usr/include/libraw/libraw.h`, `usr/include/libraw/libraw_types.h`,
  `usr/include/x86_64-linux-gnu/libheif/heif.h`, `usr/include/lcms2.h`.

libtiff is dynamically linked via `pkg-config libtiff-4`. Native runtime package
observed: `libtiff6 4.5.1+git230720-4ubuntu2.7`; development package has the same
version. Existing native codec/plugin licensing and distribution obligations
remain applicable, including x265 HEVC and AOM AV1. This task makes no patent,
redistribution, native security audit or release-package compliance claim.
The temporary inspection paths are evidence locators, never application defaults.
