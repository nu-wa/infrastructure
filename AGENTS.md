# AGENTS.md

Guide for AI agents (and people) working in this repository. `CLAUDE.md` points here. Step-by-step
how-tos live in `.claude/skills/<name>/SKILL.md`; read the matching one before you start a task.

## What this repository is

A homelab on one Proxmox host, described entirely as code:

| Layer | Where | Tool |
| --- | --- | --- |
| Proxmox VMs (create, size, network) | `proxmox/*.tf`, `proxmox/modules/` | OpenTofu, run **only** through `infra plan` / `infra apply` |
| What runs inside each VM (NixOS, Docker Compose) | `proxmox/vms/<role>/`, `proxmox/nix/`, `proxmox/flake.nix` | NixOS + sops-nix; deployed with `infra update <role>` |
| Proxmox host itself | `proxmox/host/` | `infra prod host-setup` / `host-firewall` |
| Kubernetes cluster (Talos nodes are VMs) | `proxmox/vms/talos/` (node setup), `flux/` (workloads) | Flux GitOps: the cluster pulls `main` |
| Secrets | `secrets/` (cluster), `proxmox/secrets/` (VMs, k8s bootstrap), `proxmox/infrastructure.tfvars.sops.json` | sops + age |
| UI look for third-party apps | `theme/` | `theme/build.py` |
| Automation | `tools/infra/` (Rust, binary `infra`) | `cargo`, `mise` |
| CI | `.forgejo/workflows/` | Forgejo Actions on the `runner` VM |
| Dependency updates | `renovate.json`, `.forgejo/workflows/updates.yaml`, `update-check.yaml`, `tools/infra/src/updaterisk.rs`, `updatecheck.rs` | Renovate + `infra update-risk` (comment + `risk:*` label) + `infra update-check` (offline manifest check on PRs touching `flux/`) |

Forgejo (git + CI) runs on a VM at `forge.<internal domain>`; Harbor (registry) on another. Flux
watches the `main` branch of this repository (`flux/flux-system/gotk-sync.yaml`, path `./flux`).
Internet traffic to cluster apps enters through the **KSBH** reverse proxy (Gateway API: `HTTPRoute`s on the Gateway `web`; the Ingress class `ksbh` only remains for `wildcard-certificates`);
VM services (Forgejo, Harbor, Garage, Authentik...) are fronted by **Caddy** (`proxmox/vms/caddy/`,
routes in `caddy.http_routes` of the tfvars). Identity is **Authentik** (OIDC for apps, LDAP for VM
logins); private access is **NetBird**.

## Repo map

```
flux/                 Kubernetes manifests, one folder per app/namespace
  kustomization.yaml    ROOT list of what Flux applies (an app not listed here is NOT deployed)
  *-kustomization.yaml  separate Flux Kustomizations (secrets, certificates, job, nightshift, mailarr)
  flux-system/          Flux's own manifests (generated; not applied by Flux, see "Gotchas")
  ksbh/                 the proxy, its modules (flux/ksbh/modules/*.yaml), wildcard certificates
  cert-manager/ cilium/ longhorn/ victoria-metrics/ media/ mail/ ntfy/ tools/ crowdsec/ ...
  authentik/ gitlab/ gitlab-runner/ kong/ mailu/   kept in the tree but NOT in the root list (dormant)
secrets/              sops-encrypted Kubernetes Secrets, applied by flux/secrets-kustomization.yaml
  kustomization.yaml    lists every file there; a file not listed is not applied
proxmox/
  main.tf variables.tf configuration.tf ...   OpenTofu root (VMs); inputs in variables.tf
  infrastructure.tfvars.example    documented example of every input (committed, placeholders)
  infrastructure.tfvars            real values; git-ignored. infrastructure.tfvars.sops.json is its encrypted copy
  flake.nix flake.lock             NixOS systems, one per role; `roles` lists them
  nix/                  shared modules (service-vm.nix, access.nix, secrets.nix, monitoring.nix, ...)
  vms/<role>/           configuration.nix (+ compose.nix for Docker Compose services) per VM
  secrets/vms/*.sops.yaml          per-VM secrets, decrypted on the VM by sops-nix
  host/                 the Proxmox host (firewall, packages, permissions.json)
  lab/ lab.yaml.example docs/lab.md    local throw-away Proxmox lab, mirrors production
  docs/                 operations.md (runbook), kubernetes.md, permissions.md, lab.md, roadmap.md
theme/                  shared look (tokens, fonts, sky, glow.js) and apps/<app>.css; build.py writes the results
tools/infra/            the `infra` CLI (Rust): src/main.rs wires subcommands, one module per feature
                        big features are module directories: src/apps/ (lab/prod app setup: base, deploy,
                        secrets, idp, directory, access, network, totp, ssh_test, offboard, state, wsl, talos,
                        matrix) and src/labvm/ (local PVE lab VM: ingress, install, lifecycle, qemu, ssh, host);
                        add new code to the matching submodule, keep each file focused
.forgejo/workflows/     infra-image.yaml (builds the infra image), updates.yaml (Renovate + update-risk), update-check.yaml
mise.toml               pinned tools and tasks (`mise run infra:build`, `infra:test`, `tofu:*`, `config:export`, ...)
renovate.json           Renovate configuration
.sops.yaml              which age keys encrypt which paths (public keys only)
```

Read `README.md`, `proxmox/README.md`, `proxmox/docs/operations.md` and `theme/README.md` for depth.

## How the layers fit

1. `proxmox/infrastructure.tfvars` (real) is the single source of configuration: networks, VMs,
   addresses, per-role settings (`caddy`, `runner`, `nfs`, `apps`, ...). `variables.tf` validates it.
2. `infra config-export --tfvars ...` evaluates it without contacting Proxmox and snapshots it for Nix.
   NixOS modules read the result (`generated/configuration.json`) — never edit that file.
3. OpenTofu (`infra plan`, then `infra apply`) creates/changes VMs with short-lived scoped Proxmox
   credentials. Delete/replace of VMs and disks is blocked on purpose.
4. NixOS inside the VM is changed by `infra update <role>` (activates, health-checks, rolls back on
   failure). Container services on VMs are Docker Compose bundles generated from `vms/<role>/compose.nix`.
5. Cluster workloads: commit a manifest under `flux/`, Flux applies it. Cluster secrets are sops files
   under `secrets/`, decrypted by Flux with the `secret-age-sops` key.
6. Image automation: for in-house images, Flux `ImageRepository`/`ImagePolicy`/`ImageUpdateAutomation`
   rewrite the tag in a manifest (marker comment `# {"$imagepolicy": "<ns>:<name>"}`) and **commit to
   `main` themselves**. Third-party images/charts are bumped by Renovate pull requests instead.

## Golden rules

1. **Never commit, push or stage for the user.** Leave changes in the working tree and give them the
   git commands. Never add `Co-Authored-By` or any attribution line to commits or PR text.
2. **Before the user pushes: `git pull --rebase origin main`.** Flux image automation commits to
   `main`, so local `main` is routinely behind.
3. **No manual `kubectl` mutation.** Do not apply, patch, edit, delete, scale or `flux reconcile`
   to test a change. The cluster changes only through the repo + Flux (or an `infra` command the
   user runs). Read-only `kubectl get/describe/logs` is fine (see skill `debugging-cluster-readonly`).
4. **Fix things in the layer that owns them.** NAT/DNS problems are fixed in the router config in
   this repo, not with `/etc/hosts` entries or per-client workarounds.
5. **Automation goes into the Rust `infra` tool, not shell scripts.** (`mise` tasks and the few
   existing `.sh` files are legacy glue; do not add more.) See skill `infra-tool-new-command`.
6. **Chain destructive steps into one command.** Never write "after job X finishes, run the wipe";
   put the wipe behind `&&` so it cannot run when X failed, or have the tool do both.
7. **Never read credentials. Never read private keys.** This is absolute and has no exceptions, not
   for debugging, not "just to check", not inside a pipeline, not even if the output is discarded or
   redirected. Do not open, `cat`, `grep`, decrypt, decode, diff or pipe: `*.sops.*` contents,
   `secrets/*.yaml` values, age keys (`*.agekey`, `keys.txt`, `lab-only-age-key.txt`), private SSH
   keys (`id_*` without `.pub`, `*.pem`, `*_key` files), kubeconfigs/talosconfig, `.env`, tfvars with
   real values, password files, tokens, cookies, or `kubectl get secret -o yaml/jsonpath` output
   (not even into `base64 -d`). Public keys (`*.pub`) and public age recipients are fine.
   If you need to know whether a secret exists or is wrong, check existence/metadata only
   (file listed in the kustomization, key names, a failing login message) or ask the user. Create
   secrets with an `infra` command that encrypts through a pipe (skill `create-secret`).
   If you accidentally see a secret, say so at once and do not repeat it.
7a. **Ask the user when you do not understand what to do.** If the request is ambiguous, the layer
   that owns a fix is unclear, a step is destructive or touches live infrastructure, or you would
   have to guess a value or a design, stop and ask a short, specific question (use the question tool
   if you have one) instead of guessing, improvising a workaround, or reading something you should not.
8. **Docs, examples, comments and tests use placeholders** (`example.com`, `10.0.0.x`, `<token>`),
   never real domains, IPs, emails or tokens. The `*.example` files show the style.
9. **Check that Flux actually includes new files.** Every new manifest must be listed in its folder's
   `kustomization.yaml`, and every new folder/app in `flux/kustomization.yaml` (or have its own
   `*-kustomization.yaml` listed there); every new secret file in `secrets/kustomization.yaml`.
10. **Watch long jobs with `infra job wait <log>` / `infra job status <log>`**; fail fast, report only on
    failure or finish. Do not poll silently or `sleep` loops.
11. **Do not touch live infrastructure unprompted** (plan/apply/update/prod, Talos, Proxmox). Those
    are for the user to run; you prepare the change and the exact command.
12. Do not edit generated files: `proxmox/generated/`, `flux/flux-system/gotk-*.yaml`, `theme` outputs
    (edit `theme/` sources and run `theme/build.py`), `proxmox/lab.generated.tfvars.json`.

## Verifying changes safely (all read-only / offline)

| Change | Check |
| --- | --- |
| Rust in `tools/infra` | `cargo test --manifest-path tools/infra/Cargo.toml` (or `mise run infra:test`); `mise run infra:build` |
| Theme CSS / `theme/` | `python3 theme/build.py` then `python3 theme/build.py --check` (must say up to date) |
| Kubernetes manifests | `tools/infra/target/release/infra update-check` (ports/probes/policies agree, YAML parses); `kubectl kustomize flux/<app>` (pure render, no cluster needed) — and confirm the folder is reachable from `flux/kustomization.yaml`. `kubectl apply --dry-run=server` talks to the cluster; only if the user allows. |
| Cluster secrets | the file is listed in `secrets/kustomization.yaml`; never decrypt it to check |
| OpenTofu | `mise run tofu:fmt`, `mise run tofu:validate` (no backend, no Proxmox) |
| NixOS modules | `mise run config:export` (evaluates tfvars via `infra config-export`, prints a snapshot path), then `mise run <role>:inspect` (only router/authentik have it) or `bash proxmox/nix/task.sh nixosConfigurations.<role>.config.assertions`; to build: `... nixosConfigurations.<role>.config.system.build.toplevel --no-link` |
| Compose bundle | `mise run <role>:compose` (roles: harbor, caddy, garage, forgejo, runner) |
| tfvars example | `proxmox/infrastructure.tfvars.example` must stay valid for `config-export`; use `INFRA_TFVARS_FILE` / `--tfvars` to point at the lab example when you have no real file |
| Permissions | `infra permission-plan --config <config.json> [--plan <tofu show -json>]` |

Real tfvars, sops files and a live Proxmox may be unavailable to you. If a check cannot run, say so
instead of claiming success. Dry runs that exist: `infra cluster-upgrade --plan`,
`infra rotate apply --dry-run`, `infra mail-copy --dry-run`; `infra plan` only plans (but needs the
user's access).

## The `infra` CLI

Binary: `tools/infra/target/release/infra` (build: `mise run infra:build`). Always run
`infra --help` and `infra <command> --help` for the current list and flags; commands are grouped
roughly as:

- Secrets: `rotate`, `ntfy-secret`, `nightshift-secret`, `mailarr-secret`, `prod-secrets`, `prod ...-key`
- VMs: `plan`, `apply`, `check`, `update`, `prod ...`, `sync-versions`, `config-export`, `permission-plan`
- Cluster/volumes: `cluster-upgrade`, `volume-shrink`, `metrics-backup`, `metrics-restore`, `cilium-install`
- Backups/upgrades: `backup-pull`, `forgejo-upgrade`
- Mail: `mail-setup`, `mail-copy`, `mail-dns`
- Lab: `lab`, `lab-vm`, `lab-rebuild`, `lab-apps`
- CI/process: `update-risk`, `update-check`, `job`

The same binary is built into an image (`tools/infra/Dockerfile`, workflow `infra-image.yaml`) that
cluster CronJobs run (e.g. `flux/victoria-metrics/backup.yaml`), so a change to `tools/infra` also
changes what those jobs run after the next image build.

## Where to look for what

| Question | Look at |
| --- | --- |
| How does app X get exposed/protected? | `flux/<x>/http-route*.yaml` (or `ingress.yaml`), `flux/ksbh/modules/`, skill `publish-app` |
| Who can reach what from where? | `NetworkPolicy` in `flux/<x>/network.yaml`; router firewall `proxmox/vms/router/firewall.nix` |
| A VM's services | `proxmox/vms/<role>/`; shared bits in `proxmox/nix/service-vm.nix` |
| Operations runbook (reinstall, upgrades, backups) | `proxmox/docs/operations.md` |
| Which secrets exist and how they are made | `secrets/`, `proxmox/secrets/`, `tools/infra/src/*secret*.rs`, `rotate.rs` |
| Versions pinned in the VMs | `proxmox/infrastructure.tfvars.example` (`# renovate:` comments) |
| Mail setup | `flux/mail/README.md` |
| Lab | `proxmox/docs/lab.md` |

## Gotchas

- Flux's own manifests (`flux/flux-system/`) are not applied by Flux; the user applies changes with
  `kubectl apply --server-side --force-conflicts -k flux/flux-system` (documented in operations.md).
- Flux substitutes `${...}` only where variable substitution is configured; generated ConfigMaps for
  scripts/CSS use the annotation `kustomize.toolkit.fluxcd.io/substitute: disabled`.
- A PVC that must survive removal from Git carries `kustomize.toolkit.fluxcd.io/prune: disabled`.
- Renovate ignores some paths (`ignorePaths` in `renovate.json`) and our own images (Harbor, `nuwa24/*`).
- The VMs' app versions live in `infrastructure.tfvars.example` (Renovate edits it); copying them into
  the real tfvars is `infra sync-versions <vm>...`, then `infra update <vm>`.
- `*.tfvars` are git-ignored; the encrypted copy is `proxmox/infrastructure.tfvars.sops.json`
  (the user re-encrypts after changes; see `proxmox/README.md`).

## Skills

`publish-app`, `ksbh-access`, `create-secret`, `infra-tool-new-command`, `add-nixos-vm-service`,
`volumes-and-backups`, `theme-an-app`, `renovate-update-review`, `runner-and-ci`,
`debugging-cluster-readonly`, `verify-changes`, `git-handoff`.
