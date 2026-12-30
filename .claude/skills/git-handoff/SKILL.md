---
name: git-handoff
description: How to finish a task in this repo without committing — list changed files and give the user the exact git commands (pull --rebase because Flux commits to main), plus deploy/verify steps. Use at the end of any task that changed files.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Hand off to the user

You never run `git add`, `commit`, `push`, `stash`, `reset` or `checkout` on the user's work, and you never add
`Co-Authored-By` or other attribution lines. Read-only git (`status`, `diff --stat`, `log`) is fine; do not print
diffs of `secrets/` or sops files.

Flux image automation pushes "Update the <app> image" commits to `main` every few minutes, so a plain push is often rejected.

Give the user this, adapted (list only files you changed; new files need `git add`):

```sh
git status --short
git add <paths>                      # new files too, e.g. flux/<app>/ secrets/<app>.yaml
git commit -m "feat(<area>): <what and why in one line>"
git pull --rebase origin main        # Flux's image bot commits to main
git push origin main
```

Message style (see `git log`): `feat(mailarr): ...`, `fix(router): ...`, `chore(...)`: short, says why. Independent changes
get separate commits (e.g. a `tools/infra` change apart from a manifest that depends on the new image).

Then add, in order:
1. What deploys by itself after the push (`flux/`, `secrets/`) and what does not (VM config: `infra update <role>`; tfvars:
   re-encrypt into `proxmox/infrastructure.tfvars.sops.json`; `flux/flux-system/`: manual apply).
2. Commands the user must run, each with its reason and order; destructive ones chained with `&&` to their precondition.
3. How to verify afterwards (read-only commands from skill `debugging-cluster-readonly`).
4. What you could not verify.
