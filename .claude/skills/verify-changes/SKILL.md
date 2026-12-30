---
name: verify-changes
description: Verify a change to this repo offline and read-only before handing it to the user (cargo tests, update-check, theme check, kustomize render, tofu validate, nix evaluation via infra config-export, Compose bundles). Use at the end of every task and whenever you need to prove a change works without touching live systems.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Verify safely

Run only what is offline/read-only. Report each check as run / failed / could not run (and why). Never claim
success for a check you did not run.

| Touched | Command (from repo root) |
| --- | --- |
| `tools/infra/**` | `cargo test --manifest-path tools/infra/Cargo.toml`; `mise run infra:build`; then `tools/infra/target/release/infra --help` / `<cmd> --help` |
| `theme/**` or themed outputs | `python3 theme/build.py` then `python3 theme/build.py --check` |
| `flux/<app>/**` | `tools/infra/target/release/infra update-check` (offline: YAML parses; ports, probes, Services and network policies agree); `kubectl kustomize flux/<app>`. Also check the app is reachable from `flux/kustomization.yaml`, secret files are listed in `secrets/kustomization.yaml`, and every file is in the folder's `kustomization.yaml` |
| whole cluster tree | `kubectl kustomize flux` (HelmRelease/CRD kinds are only fully validated in-cluster) |
| `proxmox/**/*.tf` | `mise run tofu:fmt` and `mise run tofu:validate` |
| NixOS (`proxmox/vms`, `proxmox/nix`, `flake.nix`) | `mise run config:export` (runs `infra config-export --tfvars proxmox/${INFRA_TFVARS_FILE:-infrastructure.tfvars}`; needs a tfvars file), then `bash proxmox/nix/task.sh nixosConfigurations.<role>.config.assertions` (`[]` = OK); deeper: `bash proxmox/nix/task.sh nixosConfigurations.<role>.config.system.build.toplevel --no-link` |
| Compose bundles | `mise run <role>:compose` for harbor, caddy, garage, forgejo, runner |
| Lab inputs | `infra lab check` (does not contact PVE) |
| Permissions impact | `infra permission-plan --config <config.json> [--plan <plan.json>]` |

Not yours to run (live): `infra plan/apply/update/prod ...`, `infra lab-rebuild` (wipes the lab), `volume-shrink`,
`cluster-upgrade`, `forgejo-upgrade`, anything with `kubectl apply|patch|delete|rollout`, `flux reconcile`.
`infra plan` only plans but needs the user's PVE access: ask first.

If `nix` or real tfvars are missing, say so. After a Nix change with new settings, make sure
`proxmox/infrastructure.tfvars.example` has the new input; the real tfvars is the user's and a missing variable
fails evaluation there.

Finish with the git hand-off (skill `git-handoff`) and the deploy commands the user should run.
