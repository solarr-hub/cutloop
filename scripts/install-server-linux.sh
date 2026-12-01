#!/usr/bin/env bash
# CutLoop — 1-Command Linux Server Installer (systemd + Auto-Update Ready!)
# Designed for headless Linux servers (e.g. 64-128 GB RAM CPU servers or multi-GPU rigs).
set -euo pipefail

REPO="${CUTLOOP_REPO:-solarr-hub/cutloop}"
INSTALL_DIR="${CUTLOOP_DIR:-/opt/cutloop}"
PORT="${CUTLOOP_PORT:-8420}"
AUTO_UPDATE_VAL="${AUTO_UPDATE:-true}"
BIN_PATH="$INSTALL_DIR/cutloop"

echo ""
echo "=========================================================="
echo "   CutLoop Linux Server Setup (Prebuilt Rust + Auto-Update)"
echo "=========================================================="

if [ "$(uname -s)" != "Linux" ] || [ "$(uname -m)" != "x86_64" ]; then
  echo "[!] This script downloads cutloop-linux-x86_64. For other OS/arch, use scripts/install.sh." >&2
  exit 1
fi

if ! command -v ffmpeg >/dev/null 2>&1; then
  echo "[*] FFmpeg not found. Install it with: sudo apt update && sudo apt install -y ffmpeg"
fi

sudo mkdir -p "$INSTALL_DIR"
sudo chown -R "$(id -u):$(id -g)" "$INSTALL_DIR"

echo "[*] Downloading latest CutLoop release from github.com/$REPO..."
URL="https://github.com/$REPO/releases/latest/download/cutloop-linux-x86_64"
curl -fL "$URL" -o "$BIN_PATH.tmp"
chmod +x "$BIN_PATH.tmp"
mv "$BIN_PATH.tmp" "$BIN_PATH"

# Bootstrap .env if missing
if [ ! -f "$INSTALL_DIR/.env" ]; then
  cat > "$INSTALL_DIR/.env" <<EOF
CUTLOOP_HOST=0.0.0.0
CUTLOOP_PORT=$PORT
EDITOR_PROVIDER=ollama
EDITOR_BASE_URL=http://127.0.0.1:11434/v1
EDITOR_API_KEY=ollama
EDITOR_MODEL=qwen3:30b-a3b
VISION_PROVIDER=ollama
VISION_BASE_URL=http://127.0.0.1:11434/v1
VISION_API_KEY=ollama
VISION_MODEL=qwen2.5vl:7b
TEACHER_ENABLED=false
TTS_PROVIDER=kokoro
QUEUE_BACKEND=sqlite
MAX_CONCURRENT_WORKERS=2
VIDEO_ENCODER=auto
UPDATE_CHECK_ENABLED=true
AUTO_UPDATE=$AUTO_UPDATE_VAL
UPDATE_CHECK_INTERVAL_MIN=360
UPDATE_REPO=$REPO
EOF
  echo "[OK] Created server .env at $INSTALL_DIR/.env (AUTO_UPDATE=$AUTO_UPDATE_VAL)"
fi

# Install systemd service with Restart=always + CUTLOOP_SUPERVISED=1
SERVICE_FILE="/etc/systemd/system/cutloop.service"
sudo tee "$SERVICE_FILE" >/dev/null <<EOF
[Unit]
Description=CutLoop Native Rust AI Video Studio
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=$(whoami)
WorkingDirectory=$INSTALL_DIR
Environment=CUTLOOP_HOME=$INSTALL_DIR
Environment=CUTLOOP_SUPERVISED=1
ExecStart=$BIN_PATH --host 0.0.0.0 --port $PORT
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
EOF

sudo systemctl daemon-reload
sudo systemctl enable --now cutloop.service

echo ""
echo "[OK] CutLoop Server is LIVE and auto-updating!"
echo "     Studio URL : http://$(hostname -I | awk '{print $1}'):$PORT"
echo "     Set Password: $BIN_PATH set-password 'YourStrongPassword' && sudo systemctl restart cutloop"
echo "     Manual Update: $BIN_PATH update && sudo systemctl restart cutloop"
echo "     Live Logs  : journalctl -u cutloop -f"
echo ""
