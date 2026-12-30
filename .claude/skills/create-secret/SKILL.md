---
name: create-secret
description: Create, add or rotate a secret (password, token, key, OIDC client secret) for a cluster app or a VM without ever printing or reading the value. Use whenever an app needs a new credential, a secret must be generated, or an existing one rotated.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Secrets: the safe way

Rule zero: **you never see a secret value.** Do not `cat`, `sops -d`, `kubectl get secret -o ...`, base64-decode,
echo, log, diff-print, or paste values into files/PRs/chat. Do not read `*.agekey`/`keys.txt`, private SSH
keys, kubeconfigs, `infrastructure.tfvars`. A redirect like `> file` of a decrypt command also leaks. Docs and
tests use placeholders.

## How secrets are stored

| Kind | File | Who decrypts |
| --- | --- | --- |
| Cluster Kubernetes Secrets | `secrets/<name>.yaml` (a normal `v1 Secret` manifest; only `data`/`stringData` encrypted), listed in `secrets/kustomization.yaml` | Flux (`secret-age-sops` key) via `flux/secrets-kustomization.yaml` |
| An app dir with its own sops (job) | `flux/job/job.env` etc.; Flux Kustomization has `decryption:` | Flux |
| VM secrets | `proxmox/secrets/vms/<role>.sops.yaml` (and `-<app>` variants such as `database-mailarr.sops.yaml`) | the VM itself (sops-nix, own age key; `infra prod secrets <role>` gives a VM its key) |
| Identity/bootstrap | `proxmox/secrets/identity.sops.yaml`, `proxmox/secrets/kubernetes/*.yaml` | admin age key (user's) |
| Real tfvars | `proxmox/infrastructure.tfvars.sops.json` | user's key |

Encryption needs only public keys (`.sops.yaml`), so encrypting new values is always possible without
any private key. Decrypting needs the user's key: that is the user's job, not yours.

## Generate a NEW random secret for an app

Use (or write) an `infra <app>-secret` command. Existing ones, to copy from:
- `infra ntfy-secret` -> `secrets/ntfy.yaml` (asks for a password on the terminal without echo)
- `infra nightshift-secret`, `infra mailarr-secret` -> `secrets/<app>.yaml` plus the matching database
  and Authentik VM files; random values come from `/dev/urandom`, go to `sops` through a pipe
- `infra prod metrics-backup-key`, `infra prod mailarr-storage-key`, `infra prod crowdsec-web-ui`,
  `infra prod pve-metrics` (talk to Garage / CrowdSec / Proxmox and store the result encrypted)

Writing a new one is skill `infra-tool-new-command`; the building blocks are `secretfile::write`,
`secretfile::random`, `apps::encrypt_for`, `admin::ask` in `tools/infra/src/`. Then tell the user the exact
command to run (they run it; it needs their terminal and, for VM files, existing recipients).
These commands refuse to overwrite an existing file; the user deletes the old file to regenerate.

## Rotate EXISTING secrets

`infra rotate template` writes `~/.config/infrastructure/rotate.env` (mode 600, never overwritten) listing the
known secrets; the user fills `generate` or pasted values, runs `infra rotate apply --dry-run`, then
`infra rotate apply`, and deletes the file. It updates every encrypted file holding the value together.
To make a new secret rotatable, add it to the `ITEMS` table in `tools/infra/src/rotate.rs` with its source
(`Random`, `Costly`, `Outside`) and a note on impact. (Check `infra rotate --help` first: another agent may be refactoring it.)

## A value only the user has (API key from a provider, etc.)

You cannot encrypt it for them without seeing it. Prepare the manifest skeleton (name, namespace, key names)
in the PR text/docs, add the file name to `secrets/kustomization.yaml`... only once it exists (a listed missing
file breaks the whole `secrets` Kustomization!), and ask the user to run, in their own terminal:
`sops secrets/<name>.yaml` (editor opens, creating the file from the matching `.sops.yaml` rule) or
a purpose-built `infra` command that reads the value with `admin::ask`.

## Consume it

In the Deployment: `env.valueFrom.secretKeyRef` / `envFrom.secretRef` naming the Secret; the Secret's
`metadata.namespace` must equal the app's namespace. Rotating a Secret does not restart pods; tell the user
(Reloader is not assumed) — a pod restart is a live action for them.

## Checklist

- [ ] File name appears in `secrets/kustomization.yaml` (the infra helper adds it automatically).
- [ ] No plaintext anywhere (`git diff` shows only `ENC[...]` for values; do not print the diff of `secrets/` into chat, just check file names).
- [ ] `.gitignore` already blocks `*.dec.yaml`, `*.decrypted.*`, `.env*`, `*.key`, `*.pem`: do not work around it.
- [ ] Tell the user which files to add in git (`git-handoff`).
