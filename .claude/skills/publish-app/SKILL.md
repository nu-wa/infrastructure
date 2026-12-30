---
name: publish-app
description: Add a new application to the Kubernetes cluster through Flux (namespace, Deployment, Service, PVC, Ingress via KSBH, NetworkPolicy, image automation, secrets by reference). Use when asked to deploy, publish, host or add an app/service/website to the cluster.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Publish an app on the cluster (Flux)

Everything is a manifest under `flux/<app>/`. Flux applies `main`; you never `kubectl apply`.
Templates to copy (read them first): `flux/ntfy/` (smallest: one file + network policy, third-party
image), `flux/nightshift/` and `flux/mailarr/` (own image from Harbor, image automation, database
secret, OIDC, NFS/Longhorn volumes, their own Flux Kustomization).

## 1. Decide the shape

- **Third-party image or Helm chart**: pin a version (tag, or `@sha256:` digest like
  `flux/mailarr/backup.yaml`). Renovate then opens update PRs (skill `renovate-update-review`).
  For a version Renovate cannot see in a plain env/string, put `# renovate: datasource=<ds> depName=<name>`
  on the line above (custom manager in `renovate.json`).
- **Own image** (built in another Forgejo repo, pushed to Harbor under `registry/<app>`): use Flux
  image automation (step 5).
- **Own Flux Kustomization or plain folder?** A plain folder with `kustomization.yaml` listed in
  `flux/kustomization.yaml` (`- ./ntfy`) is enough. Use a separate `flux/<app>-kustomization.yaml`
  (Flux `Kustomization` CR, copy `flux/nightshift-kustomization.yaml`) when the app needs its own
  sops `decryption:` block (`flux/job-kustomization.yaml`) or must be reconciled apart from the rest
  because a CRD it needs is installed by the same set (`flux/certificates-kustomization.yaml`).
  Then list that file in `flux/kustomization.yaml`.

## 2. Create the folder

```
flux/<app>/
  kustomization.yaml   namespace: <app>  + resources list (every file below)
  namespace.yaml       Namespace with label pod-security.kubernetes.io/enforce: restricted
  app.yaml             Deployment + Service (+ PVC)
  ingress.yaml         see skill ksbh-access
  network.yaml         NetworkPolicy
  image.yaml           only for own images (step 5)
```

Conventions seen in `flux/nightshift/app.yaml` and `flux/ntfy/ntfy.yaml`:
- `metadata.labels` / selectors use `app.kubernetes.io/name: <app>`; one replica with
  `strategy.type: Recreate` when the app owns a ReadWriteOnce volume.
- Pod hardening: `automountServiceAccountToken: false`, `runAsNonRoot`, `seccompProfile: RuntimeDefault`,
  container `allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]`, `readOnlyRootFilesystem: true`
  when the app allows it.
- Always set `resources.requests` and a memory `limits`.
- Probes on a health path. Service port 80 -> named container port `http`.
- Volumes: `storageClassName: longhorn` PVC sized realistically (skill `volumes-and-backups`; Longhorn cannot
  shrink, so do not over-size). Volumes in the `default` Longhorn group are backed up nightly
  (`flux/longhorn/nightly-backup.yaml`). Add `kustomize.toolkit.fluxcd.io/prune: disabled` to data PVCs.
- Database: apps use the PostgreSQL VM (not in-cluster). Its database/user comes from the
  `infra <app>-secret` pattern (skill `create-secret`).

If `kustomization.yaml` sets `namespace: <app>`, omit `metadata.namespace` in the manifests (as nightshift does);
otherwise set it on every object (as ntfy does).

## 3. Expose it

Follow skill `ksbh-access`: Ingress with `ingressClassName: ksbh`, TLS `secretName` of the wildcard
certificate for the domain (`yannis-codes`, `kys-dog` or `ksbh-rs`; certs are reflected into every
namespace by reflector). For names behind the SSO module the app name must also exist in `apps.names`
of the tfvars (user-owned, see ksbh-access).

## 4. NetworkPolicy

Write a `NetworkPolicy` for the app pods (`flux/nightshift/network.yaml` is the model):
- Ingress only from namespace `ksbh` on the container port (plus `victoria-metrics` if scraped).
- Egress: kube-dns (UDP/TCP 53) plus exactly what the app needs (database VM port 5432, Authentik via
  Caddy 443, other namespaces by namespaceSelector+podSelector). Cilium matches pods *after* service
  translation, so use container ports for in-cluster targets, and CIDR blocks for VMs.
- Take VM addresses from the tfvars/example, not from guesses; in docs use placeholders.

## 5. Image automation (own images only)

Copy `flux/nightshift/image.yaml` (`ImageRepository` + `ImagePolicy` + `ImageUpdateAutomation`):
- `ImageRepository.image: harbor.<internal domain>/registry/<app>`, `secretRef: flux-image-update-registry-auth`
  (a Secret reflected into every namespace; also add `imagePullSecrets` to the pod).
- `ImagePolicy.filterTags.pattern` must match the tag format your CI pushes (`<sha12>-<yyyymmddHHMMSS>`),
  `policy.numerical.order: asc` on the timestamp.
- `ImageUpdateAutomation.update.path` = the file holding the image line; that line ends with
  `# {"$imagepolicy": "<namespace>:<policy name>"}`. Without the marker nothing is updated. Put a
  plausible placeholder tag first.
- It commits to `main` as the Flux bot. Hence `git pull --rebase origin main` before every push.
- A `Job` whose image changes needs `kustomize.toolkit.fluxcd.io/force: enabled` (see `flux/ksbh/mailarr-site/job.yaml`).

## 6. Secrets

By reference only: the Deployment uses `secretKeyRef`/`envFrom` naming a Secret that lives encrypted in
`secrets/<app>.yaml` (cluster) — never inline values, never read the file. Make it with skill `create-secret`.
Note the namespace in the Secret must equal the app's namespace, and the Secret must exist before the pod
can start (the `secrets` Kustomization is separate).

## 7. Theme, monitoring, backups (optional)

- Third-party UI that should match the house look: skill `theme-an-app`.
- Metrics: see how `flux/victoria-metrics/` scrapes (VMServiceScrape in HelmReleases) before adding.
- Add the hostname to `apps.names` / `admin_names` in the tfvars when it should be reachable over NetBird
  with SSO (tell the user; the file is theirs).

## 8. Register and verify

1. List every new file in `flux/<app>/kustomization.yaml`; add `- ./<app>` (or `./<app>-kustomization.yaml`) to
   `flux/kustomization.yaml`; add `<app>.yaml` to `secrets/kustomization.yaml` if you made one.
2. `kubectl kustomize flux/<app>` renders without error; look for missing namespace/labels.
3. If Renovate should not handle it (own images are already ignored by `renovate.json` for Harbor/`nuwa24`), do nothing.
4. Hand off with skill `git-handoff` (do not commit). After the user pushes and Flux reconciles, check with
   skill `debugging-cluster-readonly`.
