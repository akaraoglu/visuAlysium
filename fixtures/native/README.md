# T014 independent native acceptance fixtures

`typed-v1.json` supplies independent, finite, in-domain parameters for the 18
accepted operation variants and all 16 blend tags. Parameters deliberately use
dyadic fractions, including tint ±0.03125 within the accepted ±0.1 domain.
The test exercises each variant as actual current state and also retains them
in a complete four-layer-kind tree. Unimplemented evaluators must retain exact
data and explicit unavailable-preview status under the accepted interim decision.

`tests/acceptance/tests/native_persistence.rs` constructs actual `.vlys` files
only in fresh owned OS temporary directories. It does not rewrite frozen camera,
image, reference or historical evidence fixtures. The Python standard-library
reader at `tests/acceptance/native_archive_oracle.py` independently checks ZIP64
headers, every CRC/typed hash/reference, project/index hashes, tile bits and
bounded PNG content. It also authors bounded malformed files and a real ZIP64
central directory/footer. Hash-consistent graph/numeric corruptions exercise
semantic validation beyond outer integrity rejection.

Run focused verification from the source root using the supplied explicit
environment in `docs/build.md`, or use the evidence wrapper (which sets that
environment for every child command):

```sh
python3 tests/acceptance/run_native_checks.py local-native \
  cargo test --manifest-path tests/acceptance/Cargo.toml \
  --test native_persistence --locked --offline -- --test-threads=1 --nocapture
```

The T014 draft deliberately retains an enabled failing ownership regression.
Reproduce it alone with a fresh evidence label:

```sh
python3 tests/acceptance/run_native_checks.py local-optional-ownership \
  cargo test --manifest-path tests/acceptance/Cargo.toml \
  --test native_persistence --locked --offline \
  loaded_save_options_and_its_clone_retain_optional_json_charge -- --nocapture
```

This is not the configured Integration Gate. The launcher owns that unchanged
gate on the Lead host, including Development, strict hardware and native scales.
Do not interpret the working native persistence subset as full editor/algorithm,
format matrix, performance, compositor or application acceptance.
