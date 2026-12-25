# Homelab infrastructure

OpenTofu creates Proxmox VMs. NixOS configures the operating system and services
inside them. Flux manages Kubernetes workloads.

## Configuration files

| File | Purpose |
| --- | --- |
| [proxmox/variables.tf](proxmox/variables.tf) | All user-facing input names, types, and validation |
| [proxmox/infrastructure.tfvars.example](proxmox/infrastructure.tfvars.example) | Example values: networks, VMs, public keys, versions, and policy choices |
| proxmox/infrastructure.tfvars | Your local values file, ignored by Git; you manage SOPS yourself |
| [proxmox/main.tf](proxmox/main.tf) | VM declarations using the shared provisioning module |
| proxmox/providers.tf | Proxmox API connection; token comes from the environment |
| proxmox/lab-provisioning.tfvars.example | Example local image/checksum and start inputs |
| proxmox/flake.nix and flake.lock | NixOS configurations and pinned dependencies |
| proxmox/nix/ | NixOS modules shared by the VMs |
| [proxmox/README.md](proxmox/README.md) | Layout of the proxmox folder and its documentation |
| proxmox/vms/<name>/ | Operating system and service implementation for that VM |
| proxmox/modules/nixos-vm/ | Shared OpenTofu VM implementation, called by main.tf |
| proxmox/generated/configuration.json | Generated Nix input; ignored by Git, never edited manually |

Copy the example once, or use SOPS yourself to produce infrastructure.tfvars.
The repository tasks do not run SOPS. Edit your values to change configuration.
Network keys are stable implementation
roles; their nickname, VLAN, address, bridge, and VM names are configurable.
No manually maintained site.json, access.nix, or per-VM Terraform roots remain.
The parameters.nix files only translate generated values for existing modules.

## Local commands

WSL/the workstation need Nix, Python 3.11+, jq, and mise. Install Nix using the
[official instructions](https://nix.dev/install-nix). Then:

```sh
mise install --locked
cp proxmox/infrastructure.tfvars.example proxmox/infrastructure.tfvars
mise run tofu:fmt
mise run tofu:validate
mise run config:export
mise run authentik:build
mise run authentik:image
mise run authentik:image-checksum
```

Use router or workstation in place of authentik for their build/image tasks.
`mise run nix:lock` updates the shared Nix dependency lock when intended.
Nix tasks export current variables automatically. Export uses `tofu console`,
in a provider-free temporary root and captures immutable source/configuration
snapshots under `.cache/nix-inputs`. Builds use their own snapshot, so later
exports cannot change their inputs. Export does not create state or contact
Proxmox. The ignored `generated/configuration.json` is a compatibility export.
An image build
checks NixOS assertions; inspecting assertions alone does not enforce them.

Native NixOS evaluation now reports the missing public SSH keys, SOPS references,
and router policy choices to complete in infrastructure.tfvars. Encrypted secret contents stay
in SOPS files. Private identities are supplied at runtime, not to Terraform.

VMs use one OpenTofu root, with separate workspace state for the lab. The
default `provision = {}` selects no VMs. Use `lab:image` and `lab:select` for
cumulative lab selection; keep existing image selections pinned and use
`lab:update` for guest configuration changes. See [the lab workflow](proxmox/docs/lab.md).
`lab:access:workstation` generates a separate SSH config using workstation to
resolve guest names under the configured `internal_domain` through Blocky. Set
`LAB_WORKSTATION_HOST` to a directly reachable endpoint to remove the PVE hop.
The bootstrap jump uses a forwarding-only PVE account, not root. Root login
is retained only under the explicit `lab-pve-recovery` alias.

Set `public_domain` for application routes and `internal_domain` for VM DNS
names. Blocky serves VM names privately; no external DNS records are created.
For example, use `public_domain = "lab.test"` and
`internal_domain = "machines.lab.test"`. Replace the old `domain` input with
these two values in existing tfvars.

Set `bootstrap_password_hash_file` to a private local file containing a SHA-512
hash (`umask 077; openssl passwd -6 > FILE`). The hash is never exported to Nix
or supplied as a Terraform value; tfvars contains only the local file path.
OpenTofu tracks one `terraform_data.recovery_password` resource per started
NixOS VM, dependent on VM creation/start. Both lab and production apply deliver
the hash through the PVE guest-agent REST API using the temporary API token.
`VM.GuestAgent.Unrestricted` is leased only on VMs with pending bootstrap.
State contains the source path and fingerprint, not the hash.
A changed hash schedules bootstrap again;
a failed provisioner fails apply and is retried on a subsequent plan/apply.
Guest destination paths remain in `access.bootstrap_password_hash_files`.
Password delivery does not use host or guest SSH.

PVE plan/apply tasks obtain expiring, exact-path API leases through the
restricted `proxmox.access_broker_user` SSH account (default `infra-access`).
It has a forced broker command, no interactive shell/forwarding, and sudo
permission only for the fixed broker actions. The helper runs privileged
locally; the workstation does not log in as PVE root. Planning gets refresh access, including PVE's required
`VM.Config.Disk` grant for disk metadata reads; applying derives privileges from the
saved plan. Each command deletes its API user, token, ACLs and roles afterward;
a host timer cleans expired leftovers. The API identity has no IAM privileges
and cannot mint its own credentials. Delete/replace plans and destructive disk
changes are blocked. See [the audited permission/lifecycle mapping](proxmox/docs/permissions.md).
Production uses `mise run tofu:plan` / `mise run tofu:apply` with `--tfvars` and
`--provisioning-file` matching its deployment. Existing boot/data disks and
Terraform state remain protected.

Only explicitly invoked apply tasks provision VMs; lab update prints activation commands. Keep state, plans, images, private keys,
and backup archives outside Git. Do not reinstall or destroy anything before
coordinated PostgreSQL and independent off-host Garage backups are verified.
