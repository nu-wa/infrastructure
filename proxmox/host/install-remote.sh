#!/usr/bin/env bash
# Runs on the server, in the rescue system. install-from-rescue.sh sends and starts it.
set -euo pipefail
cd "$(dirname "$0")"; . ./env; . ./disks
: "${DISKS:=/dev/disk/by-id}"
all="$system $pool $talos $unused"
iso_sha=cc4fc97b9ac3a5712ad5b665195753571923a18e11f5c2ebb113fdc29a50bd36
fail() { echo "STOP: $1" >&2; exit 1; }
disk() { readlink -e "$DISKS/$1" || fail "disk $1 was not found"; }

check() {
  case ${ROOT_ON:-$(findmnt -no SOURCE /)} in /dev/sd*|/dev/nvme*|/dev/md*|rpool*) fail "this is an installed system, not the rescue system";; esac
  for s in $all; do d=$(disk "$s")
    [ -z "$(lsblk -nro MOUNTPOINT "$d" | tr -d '\n')" ] || fail "$d is in use"; done
  mac=${MAC:-$(cat "/sys/class/net/$(ip -o -4 addr | awk -v ip="$IP" 'index($4, ip "/")==1 {print $2; exit}')/address")}
  [[ $mac =~ ^([0-9a-f]{2}:){5}[0-9a-f]{2}$ ]] || fail "the network card was not found"
  [ -c /dev/kvm ] || fail "no /dev/kvm"
  [ -d /sys/firmware/efi ] && boot=UEFI || boot=BIOS
}

case ${1:-} in
check) check
  echo "Boot mode $boot, network card $mac"; echo
  show() { for s in $1; do d=$(disk "$s"); echo "  $s  $d  $(lsblk -dno SIZE "$d")  erase, $2"; done; }
  show "$system" "then Proxmox (this disk only)"; show "$pool" "for the ZFS pool"; show "$talos" "for Talos"; show "$unused" "not used"
  ;;
install) check
  [ -f qemu.pid ] && kill "$(cat qemu.pid)" 2>/dev/null && sleep 2 || true
  echo "1/5 Tools and installer image"
  if ! command -v qemu-system-x86_64 >/dev/null || ! command -v xorriso >/dev/null || { [ $boot = UEFI ] && [ ! -e /usr/share/OVMF/OVMF_CODE_4M.fd ]; }; then
    export DEBIAN_FRONTEND=noninteractive
    { apt-get update && apt-get install -y --no-install-recommends qemu-system-x86 qemu-utils ovmf xorriso; } > apt.log 2>&1 || { tail apt.log; fail "installing the tools failed"; }
  fi
  echo "$iso_sha  pve.iso" | sha256sum -c --quiet 2>/dev/null || curl -fsS -o pve.iso https://download.proxmox.com/iso/proxmox-ve_9.3-1.iso
  echo "$iso_sha  pve.iso" | sha256sum -c --quiet || fail "the installer image is damaged"
  sed "s/@MACHEX@/${mac//:/}/; s/@MAC@/$mac/" answer.toml > answer.final
  printf 'mode = "iso"\npartition_label = "proxmox-ais"\n\n[http]\n' > mode.toml
  cp pve.iso auto.iso
  xorriso -boot_image any keep -dev auto.iso -map answer.final /answer.toml -map mode.toml /auto-installer-mode.toml > xorriso.log 2>&1 || { tail xorriso.log; fail "preparing the image failed"; }

  echo "2/5 Erasing the disks"
  vgchange -qan >/dev/null 2>&1 || true   # left by an earlier attempt
  for s in $all; do d=$(disk "$s")
    wipefs -qa $(lsblk -nrpo NAME "$d" | tail -n +2) "$d"; blkdiscard -f "$d" 2>/dev/null || fail "$d cannot be erased"; blockdev --rereadpt "$d" 2>/dev/null || true; echo "    $s"; done
  udevadm settle || true

  machine=(-machine q35,accel=kvm -cpu host -smp 8 -m "${MEM:-8G}" -display none -vnc 127.0.0.1:9
    -monitor unix:mon.sock,server,nowait -daemonize -pidfile qemu.pid
    -netdev "user,id=n,net=$NET,host=$GATEWAY,dhcpstart=$IP,hostfwd=tcp:127.0.0.1:18006-$IP:8006" -device "virtio-net-pci,netdev=n,mac=$mac")
  machine+=(-drive "file=$(disk "$system"),format=raw,if=virtio,cache=none,aio=native,discard=unmap")
  if [ $boot = UEFI ]; then cp /usr/share/OVMF/OVMF_VARS_4M.fd vars.fd
    machine+=(-drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd -drive if=pflash,format=raw,file=vars.fd); fi
  gone() { for _ in $(seq "$1"); do kill -0 "$pid" 2>/dev/null || return 0; sleep 5; done; return 1; }

  echo "3/5 Installing Proxmox (about 5 to 10 minutes)"
  qemu-system-x86_64 "${machine[@]}" -cdrom auto.iso -boot d -no-reboot; pid=$(cat qemu.pid)
  gone 300 || fail "the installer did not finish in 25 minutes"
  d=$(disk "$system"); blockdev --rereadpt "$d" || true; udevadm settle || true; sleep 2
  [ "$(lsblk -nro TYPE "$d" | grep -c part)" -ge 3 ] || fail "the installer left disk $system empty"
  vgchange -qan pve >/dev/null 2>&1 || true   # the rescue system must not hold the new volumes

  echo "4/5 Trying the new system once"
  qemu-system-x86_64 "${machine[@]}"; pid=$(cat qemu.pid)
  for i in $(seq 60); do sleep 5
    name=$(timeout 5 openssl s_client -connect 127.0.0.1:18006 </dev/null 2>/dev/null | openssl x509 -noout -checkhost "$FQDN" 2>/dev/null || true)
    case $name in *"does match"*) break;; esac; [ "$i" -lt 60 ] || fail "the new system does not start"; done
  echo "5/5 It starts. Shutting it down cleanly"
  sleep 10; echo system_powerdown | python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect("mon.sock"); s.recv(999); s.sendall(sys.stdin.buffer.read()); s.recv(999)'
  gone 36 || fail "the new system did not shut down"
  echo "Installed."
  ;;
*) fail "usage: remote.sh check|install";;
esac
