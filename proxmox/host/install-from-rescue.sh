#!/usr/bin/env bash
# Install Proxmox VE on the server from Hetzner's rescue system. Run it on the PC, in the repository.
# The unattended installer runs in a virtual machine on the server that is given only the system disk.
# ERASES all eight disks, after showing them and asking.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); repo=$(cd "$here/../.." && pwd)
work=$repo/.cache/prod/install; mkdir -p "$work"; umask 077

infra=$repo/tools/infra/target/release/infra
"$infra" config-export --tfvars "$repo/proxmox/infrastructure.tfvars" >/dev/null
conf() { jq -er "$1" "$repo/proxmox/generated/configuration.json"; }
address=$(conf .host.public_address); ip=${address%/*}
net=$(python3 -c 'import ipaddress,sys; print(ipaddress.ip_interface(sys.argv[1]).network)' "$address")
# The name of the host certificate, which Caddy checks.
fqdn=$(conf .caddy.http_routes.proxmox.tls.server_name)
hash=$(cat ~/.config/infrastructure/recovery-password.hash)
keys=$(conf '[.access.admin_ssh_keys?, .access.recovery_authorized_keys?] | [.. | strings | select(test("^(ssh|sk-ssh)-"))] | unique | @json')

cat > "$work/answer.toml" <<T
[global]
keyboard = "en-us"
country = "fr"
fqdn = "$fqdn"
mailto = "root@$fqdn"
timezone = "Europe/Paris"
root-password-hashed = "$hash"
root-ssh-keys = $keys
reboot-mode = "power-off"
[network]
source = "from-answer"
cidr = "$address"
dns = "$(conf '.host.dns_resolvers[0]')"
gateway = "$(conf .host.public_gateway)"
filter.ID_NET_NAME_MAC = "*@MACHEX@"
[network.interface-name-pinning]
enabled = true
[network.interface-name-pinning.mapping]
"@MAC@" = "$(conf .host.public_nic)"
[disk-setup]
filesystem = "ext4"
lvm.swapsize = 8
# Everything else to the root file system: VM disks live in the ZFS pool, images and backups here.
lvm.maxvz = 0
disk-list = ["vda"]
T
printf 'IP=%s\nNET=%s\nGATEWAY=%s\nFQDN=%s\n' "$ip" "$net" "$(conf .host.public_gateway)" "$fqdn" > "$work/env"
cp "$here/install-remote.sh" "$work/remote.sh"; cp "$here/disks" "$work/disks"
[ "${1:-}" = --prepare-only ] && exit

ssh_() { ssh -F /dev/null -l root -o ControlMaster=auto -o ControlPersist=60m -o ControlPath="$HOME/.ssh/cm-rescue-%C" \
  -o ServerAliveInterval=20 -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile="$work/known_hosts" "${key[@]}" "$ip" "$@"; }
key=(); [ -n "${SSH_KEY:-}" ] && key=(-i "$SSH_KEY")
echo "Connecting to the rescue system at $ip (its password, or your key)"
tar -C "$work" -c answer.toml env disks remote.sh | ssh_ 'mkdir -p /root/pve && tar -C /root/pve -x'
ssh_ 'bash /root/pve/remote.sh check'
echo; read -rp "This ERASES all eight disks above. Type ERASE to continue: " reply
[ "$reply" = ERASE ] || { echo "Nothing was changed."; exit 1; }
ssh_ 'bash /root/pve/remote.sh install'
echo "Restarting the server into Proxmox"
ssh_ 'systemctl reboot' || true
ssh_ -O exit 2>/dev/null || true
for _ in $(seq 60); do sleep 10
  if timeout 5 bash -c "</dev/tcp/$ip/8006" 2>/dev/null; then echo "Proxmox answers at $ip. Done."; exit; fi; done
echo "No answer after 10 minutes. In Robot, use Rescue > vKVM to see the screen." >&2; exit 1
