# Bootstrap attribution and license evidence

This is the new native Rust implementation of Visualysium. The reference
upstream checkout supplied for this work is pinned to
`f417b8c8d9bef1268385362bd466bdedd24a294a`.
Its LICENSE.md is preserved verbatim at the repository root. The new workspace
declares GPL-3.0-only. Its original Python dependency requirements are preserved
as `upstream-requirements.txt` for attribution/provenance; they are not Rust
runtime dependencies. Only upstream LICENSE.md and requirements.txt were used
for this assignment.

Rust dependency license identifiers in `cargo-inventory.md` are copied from
the exact locked packages' manifests, including target-specific dependencies.
They record declarations, not a completed packaging/distribution audit.

The native development packages' full Debian copyright notices are preserved
alongside this file. They include upstream authors, per-file exceptions and
license text/references. These notices describe the supplied native packages;
the executable links their libraries dynamically and does not bundle their
binaries in the source tree.

Distribution still requires a package-specific audit of linked native runtime
libraries, Exiv2 behind GExiv2, codec plugins, transitive components, corresponding
source and all required notices. No binary redistribution approval or security
audit is claimed by this bootstrap.
