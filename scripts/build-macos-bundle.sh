#!/usr/bin/env bash
# Build a native Apple Silicon Workboard archive in scratch and print its bundle directory.
set -euo pipefail
if (( $# != 1 )); then
  echo "Usage: $0 EXISTING_SCRATCH_DIRECTORY" >&2
  exit 2
fi
RUNNER_TEMP=$(cd -- "$1" && pwd -P)
repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$repo_root"
arch=$(uname -m)
if [[ "$arch" != arm64 ]]; then
  printf 'Expected native Apple Silicon arm64 runner, got: %s\n' "$arch" >&2
  exit 1
fi
bundle="soulsteads-agent-workboard-macos-arm64"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$RUNNER_TEMP/release-target}"
export CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=debuginfo
cargo +1.100.0 build --release --locked --bin soulsteads-workboard >&2
binary="$CARGO_TARGET_DIR/release/soulsteads-workboard"
"$binary" --help > /dev/null
cargo +1.100.0 metadata --format-version 1 --locked --filter-platform aarch64-apple-darwin > "$RUNNER_TEMP/cargo-metadata.json"
python3 scripts/package_native_bundle.py \
  --binary "$binary" --metadata "$RUNNER_TEMP/cargo-metadata.json" \
  --repo-root "$repo_root" --output-dir "$RUNNER_TEMP" --bundle-name "$bundle" >/dev/null
printf '%s\n' "$RUNNER_TEMP/$bundle"
