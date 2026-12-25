#!/usr/bin/env bash
# Lab only: Longhorn backup to Garage, copy to this PC, remove Longhorn, upload into a new
# bucket of the same name (the system backup records it), restore, compare checksums. Needs a running lab (`infra lab-apps talos`) and rclone
# (`mise x rclone -- proxmox/lab/apps/longhorn-test.sh`). Uses dummy data only.
set -euo pipefail
cd "$(dirname "$0")/../../.."
lab=$PWD/.cache/lab
export KUBECONFIG=$lab/talos-cluster/kubeconfig
version=1.10.1
copy=$lab/longhorn-backup
s() { ssh -F "$lab/ssh_config" -o BatchMode=yes "$@"; }
step() { echo "== $(date +%T) $*"; }
cfg() { jq -r "$1" proxmox/lab.generated.tfvars.json; }

ctl=$lab/longhorn-test.sock
s -M -S "$ctl" -f -N -o ExitOnForwardFailure=yes -L 127.0.0.1:6443:"$(cfg .talos.control_plane_vip)":6443 \
  -L 127.0.0.1:3900:10.54.10.15:3900 lab-router
trap 's -S "$ctl" -O exit lab-router 2>/dev/null || true' EXIT

garage() { proxmox/lab/apps/run-as-root.sh lab-garage <(echo "docker exec garage /garage $*") 2>/dev/null; }

# new_bucket NAME: a bucket with a fresh key; sets key_id and key_secret.
new_bucket() {
  garage key delete --yes "$1" >/dev/null || true
  local out
  out=$(garage key create "$1")
  key_id=$(awk -F': *' '/Key ID/{print $2; exit}' <<<"$out")
  key_secret=$(awk -F': *' '/Secret key/{print $2; exit}' <<<"$out")
  [ -n "$key_id" ] && [ -n "$key_secret" ] || { echo "no key from Garage" >&2; exit 1; }
  garage bucket create "$1" >/dev/null || true
  garage bucket allow --read --write --owner "$1" --key "$1" >/dev/null
  export RCLONE_CONFIG_G_TYPE=s3 RCLONE_CONFIG_G_PROVIDER=Other RCLONE_CONFIG_G_REGION=garage \
    RCLONE_CONFIG_G_ENDPOINT=http://127.0.0.1:3900 RCLONE_CONFIG_G_FORCE_PATH_STYLE=true \
    RCLONE_CONFIG_G_ACCESS_KEY_ID=$key_id RCLONE_CONFIG_G_SECRET_ACCESS_KEY=$key_secret
}

install_longhorn() { # BUCKET
  # Longhorn refuses an AWS_CERT that ends in a newline, hence the printf.
  kubectl create namespace longhorn-system --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  kubectl label --overwrite namespace longhorn-system pod-security.kubernetes.io/enforce=privileged >/dev/null
  kubectl -n longhorn-system create secret generic garage-backup \
    --from-file=AWS_ACCESS_KEY_ID=<(printf %s "$key_id") --from-file=AWS_SECRET_ACCESS_KEY=<(printf %s "$key_secret") \
    --from-literal=AWS_ENDPOINTS=https://garage.s3.lab.test --from-literal=VIRTUAL_HOSTED_STYLE=false \
    --from-file=AWS_CERT=<(printf %s "$(cfg .lab.tls_ca_certificate)") --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  helm upgrade --install longhorn longhorn --repo https://charts.longhorn.io --version $version -n longhorn-system \
    --set defaultSettings.defaultDataPath=/var/mnt/longhorn --set persistence.defaultClassReplicaCount=1 \
    --set csi.attacherReplicaCount=1 --set csi.provisionerReplicaCount=1 --set csi.resizerReplicaCount=1 \
    --set csi.snapshotterReplicaCount=1 --set longhornUI.replicas=0 \
    --set defaultBackupStore.backupTarget="s3://$1@garage/" \
    --set defaultBackupStore.backupTargetCredentialSecret=garage-backup --wait --timeout 15m >/dev/null
  kubectl -n longhorn-system wait --for=condition=Ready pod --all --timeout=10m >/dev/null
  until [ "$(kubectl -n longhorn-system get backuptarget default -o jsonpath='{.status.available}' 2>/dev/null)" = true ]; do sleep 5; done
}

uninstall_longhorn() {
  kubectl -n longhorn-system patch settings.longhorn.io deleting-confirmation-flag --type=merge -p '{"value":"true"}' >/dev/null
  helm uninstall longhorn -n longhorn-system --timeout 10m >/dev/null
  kubectl delete namespace longhorn-system --timeout=10m >/dev/null
}

app() { # writes nothing: just mounts the claim
  kubectl apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata: {name: app, namespace: longhorn-test}
spec:
  terminationGracePeriodSeconds: 1
  containers:
    - name: app
      image: busybox:1.37
      command: [sleep, "86400"]
      volumeMounts: [{name: data, mountPath: /data}]
  volumes: [{name: data, persistentVolumeClaim: {claimName: data}}]
YAML
  kubectl -n longhorn-test wait --for=condition=Ready pod/app --timeout=10m >/dev/null
}

step "bucket and Longhorn $version"
new_bucket longhorn-test
install_longhorn longhorn-test

step "dummy data"
kubectl create namespace longhorn-test --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl apply -f - >/dev/null <<YAML
apiVersion: v1
kind: PersistentVolumeClaim
metadata: {name: data, namespace: longhorn-test}
spec:
  accessModes: [ReadWriteOnce]
  storageClassName: longhorn
  resources: {requests: {storage: 1Gi}}
YAML
app
kubectl -n longhorn-test exec app -- sh -c 'dd if=/dev/urandom of=/data/blob bs=1M count=200 2>/dev/null; sync'
before=$(kubectl -n longhorn-test exec app -- sha256sum /data/blob | cut -d' ' -f1)
echo "checksum $before"

step "system backup"
kubectl -n longhorn-system delete systembackup lab --ignore-not-found >/dev/null
kubectl apply -f - >/dev/null <<YAML
apiVersion: longhorn.io/v1beta2
kind: SystemBackup
metadata: {name: lab, namespace: longhorn-system}
spec: {volumeBackupPolicy: always}
YAML
kubectl -n longhorn-system wait --for=jsonpath='{.status.state}'=Ready systembackup/lab --timeout=15m >/dev/null

step "copy the bucket to this PC"
rm -rf "$copy"
rclone sync g:longhorn-test "$copy"
rclone check g:longhorn-test "$copy"
du -sh "$copy"

step "remove the data, Longhorn and the bucket"
kubectl delete namespace longhorn-test --timeout=10m >/dev/null
until [ -z "$(kubectl -n longhorn-system get volumes.longhorn.io -o name)" ]; do sleep 5; done
uninstall_longhorn
rclone delete g:longhorn-test
garage bucket delete --yes longhorn-test >/dev/null
garage key delete --yes longhorn-test >/dev/null

step "upload into a new bucket and reinstall"
# Same bucket name: Longhorn records it in the system backup and restores from that name.
new_bucket longhorn-test
rclone sync "$copy" g:longhorn-test
rclone check "$copy" g:longhorn-test
install_longhorn longhorn-test

step "system restore"
until kubectl -n longhorn-system get systembackup lab >/dev/null 2>&1; do sleep 5; done
kubectl create namespace longhorn-test >/dev/null
kubectl apply -f - >/dev/null <<YAML
apiVersion: longhorn.io/v1beta2
kind: SystemRestore
metadata: {name: lab, namespace: longhorn-system}
spec: {systemBackup: lab}
YAML
kubectl -n longhorn-system wait --for=jsonpath='{.status.state}'=Completed systemrestore/lab --timeout=15m >/dev/null
until kubectl -n longhorn-test get pvc data >/dev/null 2>&1; do sleep 5; done
app
after=$(kubectl -n longhorn-test exec app -- sha256sum /data/blob | cut -d' ' -f1)
echo "checksum $after"
[ "$before" = "$after" ] || { echo "FAIL: data differs" >&2; exit 1; }
step "PASS: restored data is identical"
