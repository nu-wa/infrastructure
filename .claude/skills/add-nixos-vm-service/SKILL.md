---
name: add-nixos-vm-service
description: Add a new NixOS VM or a new service on an existing VM (Proxmox via OpenTofu, NixOS modules, optional Docker Compose, tfvars inputs, sops secrets, firewall, Caddy route, update with infra). Use when something should run on a VM rather than in the Kubernetes cluster.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# New VM / service on a VM

Chain: `proxmox/infrastructure.tfvars` (inputs) -> `infra config-export` -> NixOS modules in
`proxmox/vms/<role>/` -> image + `infra plan/apply` (creates the VM) -> `infra update <role>` (configures it).
You edit the repo and *prepare* the commands; the user runs anything that touches Proxmox or a VM. Real
tfvars values are the user's: you edit `proxmox/infrastructure.tfvars.example` (placeholders) and tell the
user what to put in the real file.

Use an existing small role as the template: `proxmox/vms/nfs/` (plain NixOS service),
`proxmox/vms/runner/` or `proxmox/vms/garage/` (Docker Compose service with `compose.nix`),
`proxmox/vms/crowdsec/` (service with metrics and a cluster-facing firewall rule).

## A. New service on an EXISTING VM

1. Edit `proxmox/vms/<role>/configuration.nix` (or add a module imported from it). Read settings from
   `infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json)`; add new settings as
   variables in `proxmox/variables.tf` (typed + validated), wire them in `proxmox/configuration.tf`
   (the `locals.configuration` merge) and give an example value in `infrastructure.tfvars.example`.
2. Firewall: the VM firewall is nftables; open ports via `networking.firewall.extraInputRules` (see
   `vms/nfs/configuration.nix`). If the cluster or other networks must reach it, also edit the router
   rules `proxmox/vms/router/firewall.nix` (the owning layer; no workarounds on clients).
3. Secrets: add keys to `proxmox/secrets/vms/<role>.sops.yaml`-backed sops-nix entries in
   `proxmox/nix/secrets.nix` (`byRole.<role>`); make the values with an `infra` command (skills
   `create-secret`, `infra-tool-new-command`). Never decrypt to check.
4. Public/internal URL through Caddy: add a route under `caddy.http_routes` (and `listeners` if it needs its
   own address) in the tfvars example; Caddy config is generated in `proxmox/vms/caddy/`.
5. Metrics: add the port to `proxmox/nix/metrics-ports.nix` so the collector scrapes it.
6. Verify (skill `verify-changes`): `mise run config:export`, then
   `bash proxmox/nix/task.sh nixosConfigurations.<role>.config.assertions` and a toplevel build.
7. Hand the user: `infra update <role> --tfvars proxmox/infrastructure.tfvars [--admin]` (health-checked, rolls back
   automatically if SSH/services do not come back). Use `infra update --help`. VM app versions come via
   `infra sync-versions <role>` when Renovate changed the example file.

For Docker Compose services: `proxmox/vms/<role>/compose.nix` returns `{ compose; package; }`; the role
must be in `composeRoles` in `proxmox/flake.nix` and in `dockerRoles`/`composeDirectories` in
`proxmox/nix/service-vm.nix`. The compose unit only starts after the user approved it once with
`infra prod start <role>` (condition file `/var/lib/infrastructure/<role>-start-approved`) — mention that.
Check the bundle with `mise run <role>:compose`.

## B. A NEW VM (role)

Checklist of places that know the list of roles (grep an existing role such as `crowdsec` to confirm):

1. `proxmox/vms/<role>/configuration.nix`: `imports = [ (import ../../nix/service-vm.nix { role = "<role>"; }) ];`
2. `proxmox/flake.nix`: add to `roles`; if Compose: also `composeRoles`.
3. `proxmox/nix/service-vm.nix`: only for Compose roles (`dockerRoles`, `composeDirectories`).
4. `proxmox/nix/secrets.nix`: add to the `peer` list when it should join NetBird; add `byRole.<role>` secret paths.
5. `proxmox/variables.tf`: new top-level settings object if the role has its own config (+ `configuration.tf`).
6. `proxmox/infrastructure.tfvars.example` (and `lab.tfvars.example` / `lab.yaml.example` for the lab): under
   `vms` add `{ name, vm_id, cpu_cores, memory_mib, disk_size_gib, network, address, mac, startup_order }`
   (optional `data_disk_size_gib`), then the role's settings object, `secrets.<role> = { encrypted_file = "secrets/vms/<role>.sops.yaml" }`,
   `access.recovery_authorized_keys`/bootstrap password entry, and the role in `access.ldap` lists
   (`enabled_vms`, `login_groups`, `sudo_groups`, `environment_files`). Use unique vm_id/MAC/address.
7. `mise.toml`: add `[tasks."<role>:image"]` (copy a neighbour) for building the disk image.
8. `tools/infra/src/prodsecrets.rs` has the list of roles that get age keys / SOPS files
   (`infra prod-secrets`, `infra prod secrets <role>`): add it there (small edit; coordinate if another agent is in that file).
9. Router: firewall allowances for the new network paths (`vms/router/firewall.nix`) and DNS (generated from
   the configuration; check `vms/router/dns.nix`).
10. Docs: add one line to `proxmox/docs/operations.md` if the role changes the runbook.

Create the VM (user runs, in this order; each step documented in `proxmox/docs/operations.md`):
`infra prod select <role>` (builds the image) -> `infra prod upload` -> `infra plan` -> review -> `infra apply`
-> `infra prod secrets <role>` -> `infra prod start <role>` (Compose roles) -> `infra prod backup-state`.
Delete/replace of VMs or disks is blocked by design; never propose destroying a VM without the user's explicit
decision and a verified backup (`infra backup-pull`).

Lab first: `proxmox/docs/lab.md` explains rebuilding the lab (`infra lab-rebuild --list` shows its steps).
