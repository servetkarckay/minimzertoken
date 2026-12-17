#!/usr/bin/env bash
# Build MinimizerToken and install the Rust binary, OpenCode plugin, command and
# skill into the global OpenCode configuration. No Node.js required.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OPENCODE_CONFIG="${OPENCODE_CONFIG_DIR:-$HOME/.config/opencode}"
STATE_HOME="${MINIMIZERTOKEN_HOME:-$HOME/.minimizertoken}"
CARGO_FLAGS=(--release --manifest-path "$REPO/Cargo.toml")
if [ "${MINIMIZERTOKEN_ONLINE:-0}" != "1" ]; then
  CARGO_FLAGS+=(--offline)
fi

export PATH="$HOME/.cargo/bin:$PATH"

echo "[1/4] Building minimzertoken (release)..."
cargo build "${CARGO_FLAGS[@]}"

echo "[2/4] Installing binary atomically to $OPENCODE_CONFIG/bin"
mkdir -p "$OPENCODE_CONFIG/bin"
install -m 755 "$REPO/target/release/minimzertoken" "$OPENCODE_CONFIG/bin/minimzertoken.new"
mv -f "$OPENCODE_CONFIG/bin/minimzertoken.new" "$OPENCODE_CONFIG/bin/minimzertoken"

echo "[3/4] Installing plugin/command/skill and registering plugin (Rust)"
"$OPENCODE_CONFIG/bin/minimzertoken" install-plugin --config-dir "$OPENCODE_CONFIG"

echo "[4/4] Initializing state directory at $STATE_HOME"
mkdir -p "$STATE_HOME"
MINIMIZERTOKEN_HOME="$STATE_HOME" "$OPENCODE_CONFIG/bin/minimzertoken" init

echo "Done. Try: minimzertoken summary  or  /minimzertoken"
