#!/usr/bin/env bash
# Build the native GNU/Linux bundle in scratch and print its directory.
set -euo pipefail
if (( $# != 1 )); then
  echo "Usage: $0 EXISTING_SCRATCH_DIRECTORY" >&2
  exit 2
fi
RUNNER_TEMP=$(realpath -- "$1")
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
arch=$(uname -m)
case "$arch" in
  x86_64|aarch64) target="$arch-unknown-linux-gnu" ;;
  *) printf 'Unsupported release architecture: %s\n' "$arch" >&2; exit 1 ;;
esac
bundle="soulsteads-agent-workboard-linux-$arch"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$RUNNER_TEMP/release-target}"
export CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=debuginfo
# Ubuntu 24.04 GNU/Linux build; do not include dev/test executables.
cargo +1.100.0 build --release --locked --target "$target" --bin soulsteads-workboard >&2
binary="$CARGO_TARGET_DIR/$target/release/soulsteads-workboard"
"$binary" --help > /dev/null
cargo +1.100.0 metadata --format-version 1 --locked --filter-platform "$target" > "$RUNNER_TEMP/cargo-metadata.json"
python3 scripts/package_native_bundle.py \
  --binary "$binary" --metadata "$RUNNER_TEMP/cargo-metadata.json" \
  --repo-root "$PWD" --output-dir "$RUNNER_TEMP" --bundle-name "$bundle" >/dev/null
printf '%s\n' "$RUNNER_TEMP/$bundle"
