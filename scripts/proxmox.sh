#!/usr/bin/env bash
# Make a small container on Proxmox and put CutLoop in it. Run this in the Proxmox shell.
#   bash -c "$(curl -fsSL https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/proxmox.sh)"
# Change things with: CTID, CORES=4, RAM=6144, DISK=32, BRIDGE=vmbr0, STORAGE
set -euo pipefail

# The storage that's on and has the most room for this kind of thing.
roomiest() { pvesm status -content "$1" | awk 'NR > 1 && $3 == "active" { print $6, $1 }' | sort -rn | awk 'NR == 1 { print $2 }'; }

main() {
  local repo="${CUTLOOP_REPO:-solarr-hub/cutloop}" id cores="${CORES:-4}" ram="${RAM:-6144}" disk="${DISK:-32}" bridge="${BRIDGE:-vmbr0}"
  local store tstore image ip="" _
  if ! command -v pct >/dev/null || ! command -v pvesh >/dev/null; then
    echo "Run this on your Proxmox computer, in its shell." >&2
    exit 1
  fi
  [ "$(id -u)" = 0 ] || { echo "Run this as root." >&2; exit 1; }

  id="${CTID:-$(pvesh get /cluster/nextid)}"
  if pct status "$id" >/dev/null 2>&1; then
    echo "There's already a container $id. I won't touch it." >&2
    exit 1
  fi
  store="${STORAGE:-$(roomiest rootdir)}"
  tstore="$(roomiest vztmpl)"
  if [ -z "$store" ] || [ -z "$tstore" ]; then
    echo "I couldn't find storage for containers. Turn it on under Datacenter, Storage." >&2
    exit 1
  fi

  echo "Making container $id on $store: $cores cores, $ram MB of memory, $disk GB of space."
  pveam update >/dev/null
  image="$(pveam available --section system | awk '{ print $2 }' | grep -E '^debian-1[23]-standard_' | sort -V | tail -n 1 || true)"
  [ -n "$image" ] || { echo "Proxmox didn't offer a Debian image. Check its internet connection." >&2; exit 1; }
  pveam list "$tstore" | grep -F "$image" >/dev/null || pveam download "$tstore" "$image"

  pct create "$id" "$tstore:vztmpl/$image" --hostname cutloop --ostype debian --unprivileged 1 --features nesting=1 \
    --cores "$cores" --memory "$ram" --swap 1024 --rootfs "$store:$disk" --net0 "name=eth0,bridge=$bridge,ip=dhcp" --onboot 1
  pct start "$id"

  echo "Waiting for its network..."
  for _ in $(seq 1 30); do
    ip="$(pct exec "$id" -- hostname -I 2>/dev/null | awk '{ print $1 }' || true)"
    [ -n "$ip" ] && break
    sleep 2
  done
  if [ -z "$ip" ]; then
    echo "Container $id has no network after a minute. Check the bridge ($bridge), then look inside with: pct enter $id" >&2
    exit 1
  fi

  pct exec "$id" -- bash -c "apt-get update -q && apt-get install -yq curl ca-certificates"
  pct exec "$id" -- bash -c "curl -fsSL https://raw.githubusercontent.com/$repo/main/scripts/install-server-linux.sh -o /root/install.sh && CUTLOOP_REPO='$repo' bash /root/install.sh"
  echo
  echo "To get rid of it later: pct stop $id && pct destroy $id"
}

main "$@"
