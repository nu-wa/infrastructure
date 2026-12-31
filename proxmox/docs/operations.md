# Operations

Real names, addresses and disk IDs are in the configuration, not here. Start every session with:

```sh
prod() { tools/infra/target/release/infra prod "$@"; }
```

## Two ways in

| | Recovery (default) | Admin (`--admin`, or `export INFRA_ADMIN=1`) |
|---|---|---|
| Path | WireGuard | NetBird |
| VMs | bootstrap account, recovery password | your account; asks `password;code` once per VM |
| Host | root, recovery key | root, your key (the host has no personal accounts) |
| Proxmox API | `proxmox.endpoint` | `proxmox.gui_url`, the page's proxy |

Admin mode uses your own `~/.ssh/config`. Each VM needs an alias made of `access.ssh_prefix` and its
role (the router through the workstation). `plan`, `apply`, `upload`, `proxmox-login` and the state
copies also need the host, as `<prefix>pve-access` and `<prefix>pve-recovery`; put these above any
`Host <prefix>*` block, because SSH keeps the first value it finds:

```
Host lab-host-pve-recovery
  User root
Host lab-host-pve-recovery lab-host-pve-access
  HostName <proxmox.management_address>
  Port <proxmox.ssh_port>
```

Then use `--admin` on `prod`, `plan`, `apply`, `check` and `update`:

```sh
ssh-add ~/.ssh/<your key>
export INFRA_ADMIN=1
tools/infra/target/release/infra update caddy --tfvars proxmox/infrastructure.tfvars
tools/infra/target/release/infra plan      # apply in the same mode as the plan
```

Keep the recovery path for what admin mode cannot do: installing the host, its firewall
(`host-setup` and `host-firewall` refuse `--admin`), VMs without the directory login (database),
and anything while NetBird, Authentik or Caddy is down.

## Updates

`.forgejo/workflows/updates.yaml` runs every hour (or from the Actions page): Renovate opens a pull
request per new version, then `infra update-risk` comments with a risk level and what merging
does. It needs the repository secrets `RENOVATE_TOKEN` and `GH_COM_TOKEN`. Merging a change under
`flux/` deploys it; a version in `infrastructure.tfvars.example` still has to be copied into
`infrastructure.tfvars` (`infra sync-versions <vm>`), then deployed. The comment gives the commands. Flux's own manifests (`flux/flux-system/`) are the exception: Flux does not
apply them, so after a change run `kubectl apply --server-side --force-conflicts -k flux/flux-system`.

The VMs' packages come from `proxmox/flake.lock`, which gets a pull request once a day (4:00 UTC).
`infra update-risk` reads the nixpkgs commits in it and, for security fixes in what the VMs run (and new
kernels), adds the `security` label and a comment. Merge, then `infra update <vm>...`. It compares
with the merged lock file, not with what the VMs run: after merging, update them.

## Upgrading Talos, Longhorn and Kubernetes

```sh
tools/infra/target/release/infra cluster-upgrade --plan   # show the steps
tools/infra/target/release/infra cluster-upgrade
```

Talos first goes one node at a time to the version and installer image reviewed in
`infrastructure.tfvars.example`, waiting for etcd, the nodes and volumes after each node. Longhorn
then goes one minor version at a time (it cannot go back), followed by Kubernetes, also one minor at
a time and never past what the installed Cilium is tested with. Before each stage it saves an etcd
snapshot to `~/backups/infrastructure/cluster/` (it holds every cluster secret) and backs up each
attached volume to Garage. It waits for the volumes to be healthy, asks before the next step, and
running it again goes on where it stopped. It uses your current kubectl context and
`~/talos-cluster/talosconfig`.

The volumes are also backed up every night (`flux/longhorn/nightly-backup.yaml`).

## Upgrading Forgejo

```sh
tools/infra/target/release/infra forgejo-upgrade --admin
```

It goes through every release from the running one to the newest of the same major version (`--to`
picks another end; `--skip-patches` takes only the newest of each major). Before each, it stops Forgejo and copies the database and the whole data folder
to `~/backups/infrastructure/forgejo/before-<version>/`, then updates the VM and waits until Forgejo
answers. It asks before going on to the next one, and running it again goes on where it stopped.

`--rollback <version>` puts back the backup taken before that release. Everything changed in Forgejo
since then is lost.

## Who can reach what

A site served by ksbh is private unless its Ingress carries
`ksbh.rs/excluded-modules: "private-only,sso"`: the internet gets a 403, and everyone else signs in
with Authentik. For a new private app, add its name to `apps.names` in `infrastructure.tfvars`,
which creates its DNS name and its login redirect.

## Monitoring logins

Each makes an account and writes it encrypted into `secrets/`; commit the files. Running one again
replaces the login.

```sh
infra ntfy-secret                  # the phone's password for the alerts
infra prod pve-metrics             # read-only Proxmox token (WireGuard up)
infra prod --admin crowdsec-web-ui # the CrowdSec page's login to its API
```

To change what NetBird users can reach, edit `netbird.resources`, then `prod network`.

## Disks

`host/disks` says what each disk is for. The VM pool has **no redundancy**: losing one disk loses
the pool. To add a replacement disk, on the host:

```sh
zpool add -o ashift=12 main_pool /dev/disk/by-id/<new disk>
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
infra cilium-install --kubeconfig $PWD/kubeconfig     # Flux upgrades Cilium after this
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

## CrowdSec

It records and never blocks. It reads the logs of ksbh, Caddy and Authentik through the log reader in
the cluster (`flux/victoria-metrics/log-reader.yaml`), which shows those three and nothing else; what
is logged while CrowdSec is down is skipped. Engine downtime, parser misses and scenario failures alert
through Alertmanager. Detections are on the *VM services* dashboard, and on the VM: `sudo cscli alerts list`
and `sudo cscli metrics`.
