#!/usr/bin/env bash
# Put CutLoop on a Linux server. It starts with the computer and is locked with a password.
#   curl -fsSL https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install-server-linux.sh | bash
# Change things with: CUTLOOP_PORT, CUTLOOP_DIR, AUTO_UPDATE=false
set -euo pipefail

root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo "$@"; fi; }

main() {
  local repo="${CUTLOOP_REPO:-solarr-hub/cutloop}" dir="${CUTLOOP_DIR:-/opt/cutloop}" port="${CUTLOOP_PORT:-8420}"
  # Everything in this folder gets handed to CutLoop's account, so it can't be a shared one.
  case "${dir%/}" in
    "" | /bin | /boot | /etc | /home | /lib | /mnt | /opt | /root | /sbin | /srv | /usr | /usr/local | /var | /var/lib)
      echo "Pick a folder just for CutLoop, like /opt/cutloop. $dir is shared with other things." >&2
      exit 1
      ;;
  esac
  local me group home file tmp want got from pass="" shown="the one you already set"
  [ "$(uname -s)" = Linux ] || { echo "This one is for Linux. On a Mac, use install.sh." >&2; exit 1; }
  command -v systemctl >/dev/null || { echo "This needs systemd. Without it, use install.sh and start CutLoop yourself." >&2; exit 1; }
  case "$(uname -m)" in
    x86_64) file=cutloop-linux-x86_64 ;;
    aarch64 | arm64) file=cutloop-linux-arm64 ;;
    *) echo "Sorry, CutLoop doesn't run on $(uname -m)." >&2; exit 1 ;;
  esac

  if [ "$(id -u)" = 0 ]; then
    # Never run it as root.
    me=cutloop
    home="$dir"
    id "$me" >/dev/null 2>&1 || useradd --system --user-group --home-dir "$dir" --shell /usr/sbin/nologin "$me"
  else
    command -v sudo >/dev/null || { echo "Run this as root, or install sudo." >&2; exit 1; }
    me="$(id -un)"
    home="$HOME"
  fi
  group="$(id -gn "$me")"

  # zstd unpacks the AI engine, if you add that later.
  if ! command -v ffmpeg >/dev/null || ! command -v curl >/dev/null || ! command -v zstd >/dev/null; then
    echo "Installing FFmpeg and zstd..."
    if command -v apt-get >/dev/null; then
      root apt-get update -q
      root apt-get install -yq ffmpeg curl ca-certificates zstd
    elif command -v pacman >/dev/null; then
      root pacman -S --needed --noconfirm ffmpeg curl zstd
    else
      echo "I can't install them on this Linux. CutLoop's own setup can fetch FFmpeg, but the AI on this computer needs zstd from you."
    fi
  fi

  echo "Downloading CutLoop..."
  tmp="$(mktemp -d)"
  # shellcheck disable=SC2064  # the folder is known now
  trap "rm -rf '$tmp'" EXIT
  from="https://github.com/$repo/releases/latest/download"
  curl -fL --progress-bar "$from/$file" -o "$tmp/$file"
  curl -fsSL "$from/SHA256SUMS.txt" -o "$tmp/sums"
  want="$(awk -v f="$file" '$2 == f || $2 == "*" f { print $1 }' "$tmp/sums")"
  got="$(sha256sum "$tmp/$file" | cut -d' ' -f1)"
  if [ -z "$want" ] || [ "$want" != "$got" ]; then
    echo "The download doesn't match its checksum, so I didn't install it. Try again." >&2
    exit 1
  fi

  root mkdir -p "$dir"
  root systemctl stop cutloop.service 2>/dev/null || true
  # Everything in it too: an older install may have run as someone else.
  root chown -R "$me:$group" "$dir"
  # Owned by the account it runs as, so it can update itself.
  root install -o "$me" -g "$group" -m 755 "$tmp/$file" "$dir/cutloop"

  if ! root test -f "$dir/.env"; then
    printf 'CUTLOOP_HOST=0.0.0.0\nCUTLOOP_PORT=%s\nUPDATE_CHECK_ENABLED=true\nAUTO_UPDATE=%s\nUPDATE_REPO=%s\n' "$port" "${AUTO_UPDATE:-true}" "$repo" > "$tmp/env"
    root install -o "$me" -g "$group" -m 600 "$tmp/env" "$dir/.env"
  fi

  # `cutloop status` and the rest work from any folder, on the same data as the service.
  cat > "$tmp/run" <<RUN
#!/bin/sh
if [ "\$(id -un)" = "$me" ]; then exec env CUTLOOP_HOME="$dir" "$dir/cutloop" "\$@"; fi
if [ "\$(id -u)" = 0 ]; then exec setpriv --reuid "$me" --regid "$group" --init-groups env HOME="$home" CUTLOOP_HOME="$dir" "$dir/cutloop" "\$@"; fi
exec sudo -u "$me" env HOME="$home" CUTLOOP_HOME="$dir" "$dir/cutloop" "\$@"
RUN
  root install -m 755 "$tmp/run" /usr/local/bin/cutloop

  # It's about to be on your network, so it gets a password before it starts.
  if ! root grep -q '^CUTLOOP_PASSWORD_HASH=.' "$dir/.env"; then
    pass="$(od -An -N10 -tx1 /dev/urandom | tr -d ' \n')"
    if ! printf '%s\n%s\n' "$pass" "$pass" | /usr/local/bin/cutloop set-password >/dev/null; then
      echo "I couldn't set a password, so I'm not putting this on your network." >&2
      exit 1
    fi
    shown="$pass   (write this down)"
  fi

  cat > "$tmp/unit" <<UNIT
[Unit]
Description=CutLoop
After=network-online.target
Wants=network-online.target

[Service]
User=$me
WorkingDirectory=$dir
Environment=HOME=$home
Environment=CUTLOOP_HOME=$dir
Environment=CUTLOOP_SUPERVISED=1
ExecStart=$dir/cutloop --server --host 0.0.0.0 --port $port
Restart=always
RestartSec=2
NoNewPrivileges=true

[Install]
WantedBy=multi-user.target
UNIT
  root install -m 644 "$tmp/unit" /etc/systemd/system/cutloop.service
  root systemctl daemon-reload
  root systemctl enable --now cutloop.service

  echo
  echo "CutLoop is running, and starts with this computer."
  echo "  Open:     http://$(hostname -I 2>/dev/null | awk '{ print $1 }'):$port"
  echo "  Password: $shown"
  echo "  Your own web address: press Go online on the dashboard"
  echo "  If something's wrong: journalctl -u cutloop -n 50"
}

# In a function, so a download that's cut off halfway runs nothing.
main "$@"
