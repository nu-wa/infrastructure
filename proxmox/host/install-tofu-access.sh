#!/usr/bin/env bash
set -euo pipefail
[[ $EUID -eq 0 ]] || { echo 'Run as root on PVE.' >&2; exit 1; }
source_dir=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
access_user='@ACCESS_BROKER_USER@'
jump_user='@BOOTSTRAP_JUMP_USER@'
[[ $access_user =~ ^[a-z_][a-z0-9_-]{0,30}$ && $access_user != root ]] || { echo 'Invalid broker user.' >&2; exit 1; }
[[ $jump_user =~ ^[a-z_][a-z0-9_-]{0,30}$ && $jump_user != root && $jump_user != "$access_user" ]] || { echo 'Invalid jump user.' >&2; exit 1; }
command -v sudo >/dev/null || { echo 'Install sudo with install-packages.sh first.' >&2; exit 1; }
INFRA_BROKER_MANIFEST="$source_dir/permissions.json" "$source_dir/infra" broker info
install -d -m 0755 /usr/local/libexec/infrastructure
install -m 0755 "$source_dir/infra" /usr/local/libexec/infrastructure/infra
install -m 0644 "$source_dir/permissions.json" /usr/local/libexec/infrastructure/permissions.json
install -m 0755 "$source_dir/broker-shell.sh" /usr/local/libexec/infrastructure/broker-shell.sh
create_account() {
  local account=$1 description=$2
  if getent passwd "$account" >/dev/null; then
    [[ $(getent passwd "$account" | cut -d: -f5) == "$description" && $(id -u "$account") -ne 0 && $(id -G "$account") == "$(id -g "$account")" ]] || {
      echo 'Refusing to reuse an account not owned by this installer or with additional groups.' >&2; exit 1;
    }
  else
    useradd --system --user-group --home-dir "/var/lib/$account" \
      --shell /bin/sh --comment "$description" "$account"
  fi
  install -d -o root -g root -m 0755 "/var/lib/$account"
}
create_account "$access_user" 'Infrastructure access broker'
create_account "$jump_user" 'Infrastructure bootstrap forwarding'
install -d -m 0755 /etc/ssh/authorized_keys.d
awk 'NF && $1 !~ /^#/ { print "restrict " $0 }' "$source_dir/admin-authorized-keys" > /etc/ssh/authorized_keys.d/"$access_user"
chown root:root /etc/ssh/authorized_keys.d/"$access_user"
chmod 0644 /etc/ssh/authorized_keys.d/"$access_user"
awk 'NF && $1 !~ /^#/ { print "restrict,port-forwarding " $0 }' "$source_dir/admin-authorized-keys" > /etc/ssh/authorized_keys.d/"$jump_user"
chown root:root /etc/ssh/authorized_keys.d/"$jump_user"
chmod 0644 /etc/ssh/authorized_keys.d/"$jump_user"
sudoers=$(mktemp)
trap 'rm -f "$sudoers"' EXIT
for action in info grant revoke expire delete-legacy; do
  printf '%s ALL=(root) NOPASSWD: /usr/local/libexec/infrastructure/infra broker %s\n' "$access_user" "$action" >> "$sudoers"
done
visudo -cf "$sudoers"
install -m 0440 "$sudoers" /etc/sudoers.d/infrastructure-access
install -m 0644 "$source_dir/etc/ssh/sshd_config.d/15-infrastructure-access.conf" /etc/ssh/sshd_config.d/
sshd -t
systemctl reload ssh
install -m 0644 "$source_dir/etc/systemd/system/infrastructure-tofu-access-expire.service" /etc/systemd/system/
install -m 0644 "$source_dir/etc/systemd/system/infrastructure-tofu-access-expire.timer" /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now infrastructure-tofu-access-expire.timer
echo "Installed expiring PVE access broker for restricted SSH user $access_user; no root SSH login is needed by plan/apply."
