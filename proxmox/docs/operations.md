# Operations

Real names, addresses and disk IDs are in the configuration, not here. Start every session with:

```sh
prod() { tools/infra/target/release/infra prod "$@"; }
```

## Who can reach what

A site served by ksbh is private unless its Ingress carries
`ksbh.rs/excluded-modules: "private-only,sso"`: the internet gets a 403, and everyone else signs in
with Authentik. For a new private app, add its name to `apps.names` in `infrastructure.tfvars`,
which creates its DNS name and its login redirect.

To change what NetBird users can reach, edit `netbird.resources`, then `prod network`.

## Disks

`host/disks` says what each disk is for. The VM pool has **no redundancy**: losing one disk loses
the pool. To add a replacement disk, on the host:

```sh
zpool add main_pool /dev/disk/by-id/<new disk>
```

Then add it to `pool=` in `host/disks`.

## Backups

The database VM dumps every night, into `/var/backup/postgresql`. For offsite copies, set
`database.offsite_repository` (`sftp:<user>@<user>.your-storagebox.de:restic-db`) and add
`restic_password` and `storagebox_key` (an SSH private key the box accepts) to the database SOPS
file. Nothing else is backed up by this repository.

Run `prod backup-state` after every apply: an encrypted copy of the OpenTofu state.

## Reinstalling the host

**This erases every disk.** Restore copies of your data first.

1. Activate the rescue system, reset the server, then `bash proxmox/host/install-from-rescue.sh`.
2. `prod host-setup --ssh-key <key>`, put the printed WireGuard key in your tunnel, then
   `prod access --ssh-key <key>` and `prod host-firewall`.
3. The host has a new certificate: put `/etc/pve/pve-root-ca.pem` in `caddy.http_routes.proxmox.tls`.
4. `prod upload`, `infra plan`, `infra apply`, `prod backup-state`.
5. `prod secrets router workstation`.

Then identity, in this order, after restoring the database dumps:

```sh
prod secrets database authentik caddy netbird
prod authentik        # first start can take 18 minutes
prod start caddy
prod netbird
prod link
prod verify
prod directory
prod enroll-router
prod network
prod proxmox-login
```

## Restoring data

- **Databases:** copy the dumps to the database VM, then `sudo db-restore <directory>`. It only
  fills empty databases, so do it before the apps first start.
- **Garage, Forgejo, Harbor:** restore their data before first start, then `prod secrets <vm>` and
  `prod start <vm>`. Create `runner` after Forgejo.
- **Longhorn:** version 1.10.1, `defaultDataPath=/var/mnt/longhorn`. The backup bucket must keep
  its old name, or the restore fails.

The Longhorn UI has no login of its own:

```sh
kubectl -n longhorn-system port-forward svc/longhorn-frontend 8080:80
```

## Rebuilding the cluster

```sh
prod select talos-01 talos-02 talos-03    # then infra plan, infra apply
```

Attach one empty disk from `talos=` in `host/disks` to each node (`qm set <id> -scsi1 …`). Set each
node's address at its console. Then, in `proxmox/`:

```sh
nix build .#talos-access
./result/generate-configs ~/talos-cluster     # keep private: cluster keys
cd ~/talos-cluster
talosctl apply-config --insecure -n <node> -f <node>.yaml     # each node
talosctl --talosconfig talosconfig -e <node> -n <node> bootstrap      # once
talosctl --talosconfig talosconfig -e <node> -n <node> kubeconfig .
KUBECONFIG=$PWD/kubeconfig <repo>/proxmox/vms/talos/cilium/install.sh
```

Nodes stay `NotReady` until Cilium runs. Then apply `result/rbac.json`, restore Longhorn, and
bootstrap Flux.

## Rotating secrets

```sh
infra=tools/infra/target/release/infra
$infra rotate template                 # writes ~/.config/infrastructure/rotate.env
$EDITOR ~/.config/infrastructure/rotate.env
$infra rotate apply --dry-run          # changes nothing
$infra rotate apply                    # changes the files, then says what to run
```

It changes every encrypted copy of a value together. `git checkout -- secrets flux/job proxmox/secrets`
undoes it, as long as you have not run any of the printed commands.

## Inviting someone

Once: create the sending mailbox, set `authentik.email` in `infrastructure.tfvars`, add
`authentik_smtp_password` to `secrets/vms/authentik.sops.yaml` (`sops <file>`), then
`infra prod switch authentik`.

Each time, in Authentik: *Directory → Invitations → New Invitation*, flow `homelab-invite-friends`
or `homelab-invite-family` (this decides what they can open), single use, with an expiry. Then
*Send via Email* with the template `invitation-fr-en.html`. The subject line is Authentik's own and
stays in English.
