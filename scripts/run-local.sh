#!/usr/bin/env bash
# Build and run the actual native editor. Never installs packages or runs tests.
set -euo pipefail
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd -- "$script_dir/.."
export CARGO_BUILD_JOBS=1
if [[ -d /tmp/visualysium-cargo-cache && -z ${CARGO_HOME:-} ]]; then
    export CARGO_HOME=/tmp/visualysium-cargo-cache
fi
if [[ -d /tmp/visualysium-cargo-target && -z ${CARGO_TARGET_DIR:-} ]]; then
    export CARGO_TARGET_DIR=/tmp/visualysium-cargo-target
fi
sdk=/tmp/visualysium-native-sysroot/usr
if [[ -d "$sdk/lib/x86_64-linux-gnu/pkgconfig" ]]; then
    export PATH="$sdk/bin:$PATH"
    export PKG_CONFIG_PATH="$sdk/lib/x86_64-linux-gnu/pkgconfig:$sdk/share/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
    export LIBRARY_PATH="$sdk/lib/x86_64-linux-gnu${LIBRARY_PATH:+:$LIBRARY_PATH}"
    export LD_LIBRARY_PATH="$sdk/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi
plugins=/tmp/visualysium-reference-tools/usr/lib/x86_64-linux-gnu/libheif/plugins
if [[ -d "$plugins" && -z ${LIBHEIF_PLUGIN_PATH:-} ]]; then
    export LIBHEIF_PLUGIN_PATH="$plugins"
fi
profile=debug
cargo_profile=()
if [[ ${1:-} == --release ]]; then
    profile=release
    cargo_profile=(--release)
    shift
fi
if [[ ${1:-} == -- ]]; then
    shift
fi
nice -n 15 cargo +1.96.0 build --locked --offline --jobs 1 -p visualysium-desktop --bin visualysium "${cargo_profile[@]}"
target_dir="${CARGO_TARGET_DIR:-target}"
exec "$target_dir/$profile/visualysium" "$@"
