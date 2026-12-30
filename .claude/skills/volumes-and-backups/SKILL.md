---
name: volumes-and-backups
description: Size, shrink and back up persistent volumes in the cluster (Longhorn PVCs, VictoriaMetrics metrics backup/restore, Longhorn nightly backups to Garage, database dumps). Use when choosing PVC sizes, a volume is too big/full, or backups must be added, restored or checked.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Volumes and backups

## Sizing

- Storage class `longhorn` (3 replicas by default; apps with a single node can use a custom single-replica
  class like `longhorn-nightshift-single-replica` in `flux/nightshift/app.yaml`). Bulk media is NFS
  (`nfs-media` PV/PVC, `flux/media/nfs-pvc.yaml`) from the `nfs` VM.
- **Longhorn volumes can be expanded but never shrunk in place**, and every replica uses real disk on a pool
  without redundancy. Start small (ntfy: 64Mi, *arr config: 1Gi) and grow by editing `requests.storage`
  (the class has `allowVolumeExpansion: true`). Do not request "plenty" up front.
- Data PVCs get `kustomize.toolkit.fluxcd.io/prune: disabled` so removing the file from Git does not delete data.
- Volumes in the `default` Longhorn recurring-job group are backed up nightly (7 kept) by
  `flux/longhorn/nightly-backup.yaml` to Garage (same server: protects against bad changes, not disk loss).

## Shrink an oversized volume

`infra volume-shrink <namespace>/<claim>=<size>[,empty] ...` (see `infra volume-shrink --help`, code in
`tools/infra/src/volumes.rs`). It suspends Flux and the app, copies the files onto a new smaller volume, gives it
the old claim's name and keeps the old volume until the app runs again. **The app is down while it runs** and it
needs kubectl: the user runs it. Steps for you: (1) change `requests.storage` in the manifest to the new size so Git
matches; (2) tell the user the exact command, e.g. `infra volume-shrink <ns>/<claim>=<size>`; (3) Flux resumes afterward.
`,empty` skips copying (only for disposable data). Do not run it yourself.

## VictoriaMetrics metrics

`flux/victoria-metrics/backup.yaml` runs `infra metrics-backup` hourly: nightly backup to Garage bucket
`vm-backups`, weekly dated copies (kept three months), and when the volume passes the limit (70%) a last
backup then deletion of all metrics. Credentials: `secrets/vm-backup.yaml`, made by `infra prod metrics-backup-key`.
Restore (user runs; VictoriaMetrics is down meanwhile): `infra metrics-restore [latest|weekly/<date>|full/<date>]`.

## Other backups

- Databases: the database VM dumps nightly; `infra backup-pull` takes a fresh dump now and copies it to the user's
  machine; offsite via `database.offsite_repository` (see `proxmox/docs/operations.md`, "Backups").
- Mail: `flux/mailarr/backup.yaml` (rclone CronJob, Garage to Garage); Stalwart state is in PostgreSQL.
- Before any risky change: `infra cluster-upgrade --plan`, `infra forgejo-upgrade` do their own backups.
- OpenTofu state: `infra prod backup-state` after every apply, `infra prod fetch-state` to restore.
- Retired apps: `infra mailu-retire` (backs up the unused Mailu volumes, then deletes them — destructive; user decides).

## Adding a CronJob backup for a new app

Copy `flux/mailarr/backup.yaml` (rclone to a Garage bucket; S3 keys in a secret made by an `infra prod ...-key` style
command, see `infra prod mailarr-storage-key` and skill `create-secret`). Required: `concurrencyPolicy: Forbid`,
`activeDeadlineSeconds`/`backoffLimit`, restricted pod security, NetworkPolicy egress to Garage's address. Restore
instructions go in a comment at the top of the file, like the existing ones.

Never wipe or delete a volume/bucket as a separate "later" step; chain it behind the verified backup in one command.
