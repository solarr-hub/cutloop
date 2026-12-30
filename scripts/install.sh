#!/usr/bin/env bash
# Install CutLoop on a Mac or a Linux desktop, for you only. No sudo.
#   curl -fsSL https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install.sh | bash
set -euo pipefail

# Folders with an older CutLoop's things in them: the usual places, and one folder down. Newest first.
old_folders() {
  local d where=("$HOME/cutloop" "$HOME/Downloads" "$HOME/Desktop" "$HOME/Documents") under=() at=()
  # On a Linux that isn't in English these have other names.
  if command -v xdg-user-dir >/dev/null; then where+=("$(xdg-user-dir DOWNLOAD)" "$(xdg-user-dir DESKTOP)" "$(xdg-user-dir DOCUMENTS)"); fi
  for d in "${where[@]}"; do
    if [ "$d" != "$HOME" ]; then under+=("$d"/*); fi
  done
  for d in "$HOME" "${where[@]}" "${under[@]}"; do
    if [ -f "$d/data/cutloop.db" ]; then at+=("$d/data/cutloop.db"); fi
  done
  # shellcheck disable=SC2012  # find can't sort by date on a Mac
  if [ ${#at[@]} -gt 0 ]; then ls -t "${at[@]}" | sed 's|/data/cutloop\.db$||' | awk '!seen[$0]++'; fi
}

# The version of the CutLoop that's open on this port, or nothing.
open_version() {
  local said version
  said="$(curl -fs --noproxy '*' --max-time 3 "http://127.0.0.1:$1/health" || true)"
  case "$said" in *'"cutloop-rust"'*) ;; *) return 0 ;; esac
  version="$(printf '%s' "$said" | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')"
  echo "${version:-an old one}"
}

# Is this program that version? CutLoop sets up a folder even when it's only asked that. In a
# throwaway one, so the next install doesn't find an empty CutLoop and take it for the one in use.
is_version() {
  local dir same=1
  dir="$(mktemp -d)"
  if CUTLOOP_HOME="$dir" "$1" version </dev/null | grep -F "CutLoop v$2 (" >/dev/null; then same=0; fi
  rm -rf "$dir"
  return "$same"
}

main() {
  local repo="${CUTLOOP_REPO:-solarr-hub/cutloop}" bin="$HOME/.local/bin" file tmp want got from apps data old="" others="" start="$HOME" cmd=cutloop port open d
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
  fi
  # Otherwise look in the usual places. Only one, and nothing newer in use? That's it. More than one
  # and it's not for me to guess.
  if [ -z "$old" ] && [ -z "${CUTLOOP_HOME:-}" ]; then
    echo "Looking for an older CutLoop in Downloads, Desktop and Documents..."
    if [ "$(uname -s)" = Darwin ]; then echo "Your Mac may ask if that's OK. If you never had CutLoop before, you can say no."; fi
    others="$(old_folders)"
    if [ -n "$others" ] && [ ! -f "$data/data/cutloop.db" ] && [ "$(printf '%s\n' "$others" | wc -l)" -eq 1 ]; then
      old="$others"
      others=""
    fi
  fi
  if [ "$(uname -s)" = Linux ]; then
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
  elif [ -n "$others" ] && [ ! -f "$data/data/cutloop.db" ]; then
    echo "I found more than one older CutLoop folder, so I didn't open one. To use one, type its line each time. The last one used is first:"
    printf '%s\n' "$others" | while IFS= read -r d; do echo "  CUTLOOP_HOME=\"$d\" $cmd"; done
    echo "To start fresh instead, type: $cmd"
    echo "The older folders stay as they are."
  else
    echo "It keeps everything in: $data"
    if [ -n "$others" ]; then
      echo "There are older CutLoop folders too. To use one instead, type its line each time:"
      printf '%s\n' "$others" | while IFS= read -r d; do echo "  CUTLOOP_HOME=\"$d\" $cmd"; done
      others=""
    else
      echo "To use an older CutLoop folder instead, type: CUTLOOP_HOME=\"/that/folder\" $cmd"
    fi
  fi
  if [ "$(uname -s)" = Darwin ] && ! command -v brew >/dev/null && [ ! -x /opt/homebrew/bin/brew ] && [ ! -x /usr/local/bin/brew ]; then
    echo "One more thing: CutLoop's setup needs Homebrew on a Mac. Get it from https://brew.sh first."
  fi
  # Opening CutLoop while another one is open only shows that other one.
  port="$(sed -n "s/^[[:space:]]*CUTLOOP_PORT[[:space:]]*=[[:space:]]*[\"']\{0,1\}\([0-9][0-9]*\).*/\1/p" "${CUTLOOP_HOME:-${old:-$data}}/.env" 2>/dev/null | tail -n 1 || true)"
  open="$(open_version "${port:-8420}")"
  if [ -n "$open" ] && ! is_version "$bin/cutloop" "$open"; then
    echo "Another CutLoop ($open) is still open. Close it, then open CutLoop again to get this one."
    return
  fi
  if [ "${1:-}" != --no-launch ] && [ -z "$others" ] && [ -t 1 ]; then
    rm -rf "$tmp"
    cd "$start"
    exec "$bin/cutloop"
  fi
}

# In a function, so a download that's cut off halfway runs nothing.
main "$@"
