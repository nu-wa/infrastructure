#!/usr/bin/env bash
# Read-only inventory of the OLD server. Changes nothing and prints no secret values.
#   collect-inventory.sh host   # as root on the Proxmox host (reads inside VMs via the guest agent)
#   collect-inventory.sh k8s    # wherever kubectl works
# Output: ./inventory-<mode>/
set -u
mode=${1:?usage: collect-inventory.sh host|k8s}
out=inventory-$mode
mkdir -p "$out"; chmod 700 "$out"
run() { echo "\$ $*"; "$@" 2>&1; echo; }

# Runs inside each Linux VM. Names and sizes only: no env values, no file contents.
guest_script() {
  cat <<'GUEST'
export PATH=$PATH:/usr/sbin:/sbin
run() { echo "\$ $*"; sh -c "$*" 2>&1; echo; }
run 'hostname; grep PRETTY /etc/os-release; uname -r'
run 'ip -br addr; ip route'
run 'lsblk -o NAME,SIZE,FSTYPE,MOUNTPOINT; df -hT -x tmpfs -x devtmpfs -x overlay'
run 'grep -v "^#" /etc/fstab; exportfs -v; findmnt -t nfs,nfs4,cifs'
run 'ss -tlnup'
run 'systemctl list-units --type=service --state=running --no-legend --plain'
run 'systemctl list-timers --no-legend; ls /etc/cron.d /etc/cron.daily /var/spool/cron/crontabs'
run 'du -xsh /home/* /root /srv/* /opt/* /var/lib/* /etc 2>/dev/null | sort -h | tail -30'
run 'du -xh --max-depth=2 /srv /usr/local/docker /var/local/docker 2>/dev/null'
run 'ls -la /srv /usr/local/docker /var/local/docker'
run 'find / -xdev \( -name "docker-compose*.y*ml" -o -name "compose*.y*ml" \) -not -path "/var/lib/docker/*" 2>/dev/null'
if command -v docker >/dev/null; then
  run 'docker ps -a --format "{{.Names}}  {{.Image}}  {{.Status}}"'
  run 'docker ps -aq | xargs -r docker inspect -f "{{.Name}} project={{index .Config.Labels \"com.docker.compose.project.working_dir\"}} mounts:{{range .Mounts}} {{.Source}}->{{.Destination}}{{end}}"'
  run 'docker ps -aq | xargs -r docker inspect -f "{{.Name}} env names:{{range .Config.Env}} {{index (split . \"=\") 0}}{{end}}"'
  run 'docker system df -v'
  for c in $(docker ps --format '{{.Names}} {{.Image}}' | awk '/postgres/{print $1}'); do
    run "docker exec $c sh -c 'psql -U \"\${POSTGRES_USER:-postgres}\" -Atc \"select datname, pg_size_pretty(pg_database_size(datname)) from pg_database\"; postgres --version'"
  done
  for c in $(docker ps --format '{{.Names}} {{.Image}}' | awk '/garage/{print $1}'); do
    run "docker exec $c /garage bucket list; docker exec $c /garage status"
  done
fi
command -v garage >/dev/null && run 'garage bucket list; garage status'
GUEST
}

if [ "$mode" = host ]; then
  {
    run hostname; run pveversion -v
    run lsblk -o NAME,SIZE,TYPE,FSTYPE,MODEL,SERIAL,MOUNTPOINT
    run ls -l /dev/disk/by-id
    for d in /dev/sd?; do run smartctl -H -A "$d"; done
    run zpool status -P; run zpool list -v
    run zfs list -t all -o name,type,used,refer,volsize
    run df -hT; run pvesm status
    run ip -br addr; run ip route; run cat /etc/network/interfaces
    run nft list ruleset; run cat /etc/fstab
    run systemctl list-units --type=service --state=running --no-legend --plain
    run systemctl list-timers --all
    run ls -la /root /etc/cron.d /var/spool/cron/crontabs /var/lib/vz/dump /var/lib/vz/template/iso
    run du -xsh /root /home /srv /opt /var/lib/vz
  } > "$out/host.txt"

  qm list > "$out/vms.txt"
  for id in $(qm list | awk 'NR>1{print $1}'); do
    { run qm config "$id"; run qm listsnapshot "$id"; } | grep -vE '^(cipassword|sshkeys):' > "$out/vm-$id-config.txt"
    if ! qm status "$id" | grep -q running; then
      echo "stopped: contents not read" > "$out/vm-$id-inside.txt"
    elif ! qm agent "$id" ping >/dev/null 2>&1; then
      echo "no guest agent: contents not read" > "$out/vm-$id-inside.txt"
    else
      echo "reading VM $id"
      guest_script | qm guest exec "$id" --timeout 600 --pass-stdin 1 -- /bin/sh -s |
        python3 -c 'import json,sys; r=json.load(sys.stdin); print(r.get("out-data",""), r.get("err-data",""), "exit:", r.get("exitcode","timed out"))' \
        > "$out/vm-$id-inside.txt" 2>&1
    fi
  done
  grep -HE '^(stopped|no guest agent)|exit: [^0]' "$out"/vm-*-inside.txt
else
  {
    run kubectl version; run kubectl get nodes -o wide; run kubectl get ns
    run kubectl get deploy,sts,ds,cronjob -A -o wide
    run kubectl get pvc,pv -A
    run kubectl get storageclass
    run kubectl get svc,ingress -A -o wide
    run kubectl get gateway,httproute,tcproute -A
    run kubectl get helmrelease,kustomization,gitrepository,helmrepository -A
    run kubectl get clusters.postgresql.cnpg.io,databases.postgresql.cnpg.io,scheduledbackups.postgresql.cnpg.io -A
    run kubectl -n longhorn-system get volumes.longhorn.io -o custom-columns=NAME:.metadata.name,PVC:.status.kubernetesStatus.pvcName,NS:.status.kubernetesStatus.namespace,SIZE:.spec.size,USED:.status.actualSize,STATE:.status.state,LASTBACKUP:.status.lastBackupAt
    run kubectl -n longhorn-system get backuptargets.longhorn.io,backupvolumes.longhorn.io,recurringjobs.longhorn.io,systembackups.longhorn.io
    run kubectl get secret,configmap -A --no-headers -o custom-columns=KIND:.kind,NS:.metadata.namespace,NAME:.metadata.name
  } > "$out/cluster.txt"
  for p in $(kubectl get pod -A -l cnpg.io/instanceRole=primary -o jsonpath='{range .items[*]}{.metadata.namespace}/{.metadata.name} {end}'); do
    run kubectl -n "${p%/*}" exec "${p#*/}" -c postgres -- psql -U postgres -Atc 'select datname, pg_size_pretty(pg_database_size(datname)) from pg_database'
  done > "$out/databases.txt"
fi
echo "wrote $out/"
