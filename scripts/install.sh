#!/usr/bin/env bash
# CutLoop — One-Command Linux & macOS Installer + Launcher (Native Rust Binary)
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

NO_LAUNCH=0
PORT=8420
for arg in "$@"; do
  case "$arg" in
    --no-launch) NO_LAUNCH=1 ;;
    --port=*) PORT="${arg#*=}" ;;
  esac
done

echo ""
echo "======================================================"
echo "   CutLoop v0.1 — Native Rust AI Video Studio Setup"
echo "======================================================"
echo "[i] Platform: $(uname -s) ($(uname -m))"

# 1. Check FFmpeg
if ! command -v ffmpeg >/dev/null 2>&1; then
  if [ "$(uname -s)" = "Darwin" ] && command -v brew >/dev/null 2>&1; then
    brew install ffmpeg
  else
    echo "[!] Please install FFmpeg (e.g. sudo apt install ffmpeg) and re-run." >&2
    exit 1
  fi
fi
echo "[OK] FFmpeg detected"

# 2. Build native Rust binary if not present
BIN="$REPO_ROOT/target/release/cutloop"
if [ ! -x "$BIN" ]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "[!] Rust cargo not found. Download a prebuilt release binary from GitHub Releases or install Rust via https://rustup.rs" >&2
    exit 1
  fi
  echo "[*] Compiling max-optimized native Rust binary (opt-level=3, fat LTO, mimalloc)..."
  cargo build --release
fi
echo "[OK] Native binary ready: $BIN"

# 3. Bootstrap .env
if [ ! -f "$REPO_ROOT/.env" ]; then
  cp "$REPO_ROOT/.env.example" "$REPO_ROOT/.env"
  echo "[OK] Created .env from .env.example"
fi

echo ""
echo "[OK] CutLoop ready at http://127.0.0.1:$PORT"
if [ "$NO_LAUNCH" -eq 0 ]; then
  exec "$BIN" --port "$PORT"
fi
