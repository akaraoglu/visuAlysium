#!/usr/bin/env bash
# Build and run the actual native editor. Never installs packages or runs tests.
set -euo pipefail
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd -- "$script_dir/.."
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
identity_flags=()
skip_build=0
skip_identity_sync=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --release)
            profile=release
            cargo_profile=(--release)
            identity_flags=(--release)
            shift
            ;;
        --no-build)
            skip_build=1
            shift
            ;;
        --no-identity-sync)
            skip_identity_sync=1
            shift
            ;;
        --)
            shift
            break
            ;;
        *)
            break
            ;;
    esac
done
target_dir="${CARGO_TARGET_DIR:-target}"
binary="$target_dir/$profile/visualysium"
if [[ $skip_build -eq 0 || ! -x "$binary" ]]; then
    cargo build --locked --offline -p visualysium-desktop --bin visualysium "${cargo_profile[@]}"
fi
if [[ $skip_identity_sync -eq 0 && ${VISUALYSIUM_PRIVATE_DISPLAY:-0} != "1" && -x "$script_dir/sync-local-identity.py" ]]; then
    "$script_dir/sync-local-identity.py" "${identity_flags[@]}" || true
fi
exec "$binary" "$@"
