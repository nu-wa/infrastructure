---
name: renovate-update-review
description: How dependency updates (Renovate PRs, the update-risk comment and label, the update-check CI) work in this repo and how to review one safely. Use when asked to review, merge-check or explain an update PR, or when a PR fails update-check.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Update PRs: Renovate, update-risk, update-check

Source of truth (re-read; they change): `renovate.json`, `.forgejo/workflows/updates.yaml`,
`.forgejo/workflows/update-check.yaml`, `tools/infra/src/updaterisk.rs`, `tools/infra/src/updatecheck.rs`,
`tools/infra/src/versions.rs`, and "Updates" in `proxmox/docs/operations.md`. Do not edit them unless the task is about them.

## Pipeline

1. `.forgejo/workflows/updates.yaml` runs hourly: Renovate opens PRs, then `infra update-risk` comments on every open
   update PR (risk, what merging does, release-note findings, "After merging" checklist) and sets exactly one
   `risk:low|medium|high` label; security fixes also get the `security` label.
2. `.forgejo/workflows/update-check.yaml` runs `infra update-check` on every PR touching `flux/**` (offline, no cluster).
   It requires all YAML under `flux/` to parse and compares workloads' container ports with NetworkPolicy /
   CiliumNetworkPolicy ingress ports, Service `targetPort`s, probe ports and `*LISTEN*`/`*PORT*` env vars. Workloads
   without declared ports and Helm-chart pods are not checked. Run it locally: `infra update-check --help`, then
   `tools/infra/target/release/infra update-check`.
3. Renovate policy in `renovate.json`: nothing automerges; `minimumReleaseAge` is 3 days; majors, pre-1.0 minors and minors
   of stateful apps wait for approval in the dependency dashboard (stateful ones also wait longer); security updates ignore
   the schedule. Our own images (Harbor, `nuwa24/*`) are disabled: Flux image automation handles them. `ignorePaths` lists
   dormant folders.

## What merging does

- Changes under `flux/` deploy automatically after merge (Flux watches `main`).
- VM app versions live in `proxmox/infrastructure.tfvars.example`; after merging the user runs `infra sync-versions <vm>...`
  and `infra update <vm>`. `proxmox/flake.lock` bumps need `infra update <roles>`.
- `flux/flux-system/` is applied by hand by the user.

## Reviewer rules

- **Never merge a PR whose comment says "Could not analyse" without reading the upstream release notes** (it is not a clean result).
- **Stateful apps** (databases, Longhorn volumes, Authentik, Forgejo, mail, metrics, registry): back up first (skill
  `volumes-and-backups`), then merge, then run the comment's "After merging" checklist. Forgejo goes through
  `infra forgejo-upgrade`; Talos/Longhorn/Kubernetes through `infra cluster-upgrade`, never by merging blindly.
- **If ports or env vars change**, keep the policy ports in step: update the `NetworkPolicy`, Service `targetPort`, probes
  and Ingress backend in the same PR; `update-check` should then pass.
- Check what a new version can break: env var names, args, ports, probes, volume paths, ConfigMap contents, Helm values
  (read the chart's upgrade notes), image user/UID versus our `securityContext`, themed UIs (skill `theme-an-app`).
- You do not merge, commit or push (AGENTS.md); put needed manifest fixes in the working tree and hand off with skill
  `git-handoff`. Rollback = revert the commit (Flux restores the manifest); data migrations do not roll back.
- Report: what changes, what could break, post-rollout read-only checks (skill `debugging-cluster-readonly`), rollback.
