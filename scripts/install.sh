#!/usr/bin/env bash
# Install CutLoop on a Mac or a Linux desktop, for you only. No sudo.
#   curl -fsSL https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install.sh | bash
set -euo pipefail

main() {
  local repo="${CUTLOOP_REPO:-solarr-hub/cutloop}" bin="$HOME/.local/bin" file tmp want got from apps data old="" start="$HOME" cmd=cutloop
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) file=cutloop-linux-x86_64 ;;
    Linux-aarch64 | Linux-arm64) file=cutloop-linux-arm64 ;;
    Darwin-arm64) file=cutloop-macos-arm64 ;;
    Darwin-x86_64) file=cutloop-macos-x86_64 ;;
    *) echo "Sorry, CutLoop doesn't run on $(uname -s) $(uname -m)." >&2; exit 1 ;;
  esac

  echo "Downloading CutLoop..."
  tmp="$(mktemp -d)"
  # shellcheck disable=SC2064  # the folder is known now
  trap "rm -rf '$tmp'" EXIT
  from="https://github.com/$repo/releases/latest/download"
  curl -fL --progress-bar "$from/$file" -o "$tmp/$file"
  curl -fsSL "$from/SHA256SUMS.txt" -o "$tmp/sums"
  want="$(awk -v f="$file" '$2 == f || $2 == "*" f { print $1 }' "$tmp/sums")"
  if command -v sha256sum >/dev/null; then
    got="$(sha256sum "$tmp/$file" | cut -d' ' -f1)"
  else
    got="$(shasum -a 256 "$tmp/$file" | cut -d' ' -f1)"
  fi
  if [ -z "$want" ] || [ "$want" != "$got" ]; then
    echo "The download doesn't match its checksum, so I didn't install it. Try again." >&2
    exit 1
  fi

  mkdir -p "$bin"
  chmod +x "$tmp/$file"
  mv "$tmp/$file" "$bin/cutloop"

  # Older versions kept everything in the folder they were started from. Stay with it.
  if [ -f "$PWD/data/cutloop.db" ]; then old="$PWD"; fi
  data="$HOME/Library/Application Support/CutLoop"
  if [ "$(uname -s)" = Linux ]; then
    data="${XDG_DATA_HOME:-$HOME/.local/share}/cutloop"
    apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
    mkdir -p "$apps"
    # Installed again from somewhere else: keep the folder the menu entry already uses.
    if [ -z "$old" ] && [ -f "$apps/cutloop.desktop" ]; then
      old="$(sed -n 's/^Path=//p' "$apps/cutloop.desktop" | head -n 1)"
      if [ ! -f "$old/data/cutloop.db" ]; then old=""; fi
    fi
    cat > "$apps/cutloop.desktop" <<DESK
[Desktop Entry]
Type=Application
Name=CutLoop
Comment=Turn streams into clips
Exec="$bin/cutloop"
Path=${old:-$HOME}
Terminal=true
Categories=AudioVideo;
DESK
  fi

  case ":$PATH:" in
    *":$bin:"*) echo "Installed. Start it any time by typing: cutloop" ;;
    *)
      cmd="$bin/cutloop"
      echo "Installed. Start it any time by typing: $cmd"
      if [ "$(uname -s)" = Darwin ]; then
        echo "To type just cutloop, run this once and open a new terminal:"
        # shellcheck disable=SC2016  # it's for them to paste
        echo '  echo '\''export PATH="$HOME/.local/bin:$PATH"'\'' >> ~/.zprofile'
      fi
      ;;
  esac
  if [ -n "${CUTLOOP_HOME:-}" ]; then
    echo "It keeps everything in: $CUTLOOP_HOME"
  elif [ -n "$old" ]; then
    start="$old"
    echo "Your channels and clips are in $old, so I'll open that."
    echo "From any other folder, type: CUTLOOP_HOME=\"$old\" $cmd"
  else
    echo "It keeps everything in: $data"
    echo "To use an older CutLoop folder instead, type: CUTLOOP_HOME=\"/that/folder\" $cmd"
  fi
  if [ "$(uname -s)" = Darwin ] && ! command -v brew >/dev/null && [ ! -x /opt/homebrew/bin/brew ] && [ ! -x /usr/local/bin/brew ]; then
    echo "One more thing: CutLoop's setup needs Homebrew on a Mac. Get it from https://brew.sh first."
  fi
  if [ "${1:-}" != --no-launch ] && [ -t 1 ]; then
    rm -rf "$tmp"
    cd "$start"
    exec "$bin/cutloop"
  fi
}

# In a function, so a download that's cut off halfway runs nothing.
main "$@"
