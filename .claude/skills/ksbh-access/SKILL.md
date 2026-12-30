---
name: ksbh-access
description: Control who can reach a cluster app through the KSBH proxy (private-only vs public, SSO, SSO for admins only, proof of work, wildcard TLS). Use when writing or changing an Ingress, making a site public or private, or adding a login in front of an app.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# KSBH ingress and access

KSBH is the reverse proxy for cluster apps: `ingressClassName: ksbh`. Its behaviour is controlled by
annotations on the Ingress and by `ModuleConfiguration` objects in `flux/ksbh/modules/`. Read those files'
header comments; they are the authority.

## Defaults (from `flux/ksbh/modules/`)

- `private-only` is **global**: every site answers 403 to the internet unless its Ingress opts out.
  Private networks allowed are in the ConfigMap in `flux/ksbh/modules/private-only.yaml`
  (NetBird users, management network). Forgetting an annotation closes a site, never opens it.
- Other global modules: `ban-list`, `scanner`, `rate-limit`, `robots`.
- Opt-in modules via annotation: `sso` (Authentik login, everyone allowed in "apps"), `sso-admins` (same
  but for administrators only; for apps without accounts of their own), `pow` (proof of work, for public
  sites opened in a browser).

## Annotations

| Goal | Annotation(s) on the Ingress |
| --- | --- |
| Private (NetBird/management only), no login | none |
| Private + Authentik login | `ksbh.rs/modules: "sso"` |
| Private + admins only | `ksbh.rs/modules: "sso-admins"` (e.g. `flux/ntfy/ntfy.yaml`) |
| Public site | `ksbh.rs/excluded-modules: "private-only"` |
| Public + proof of work | `ksbh.rs/excluded-modules: "private-only"` and `ksbh.rs/modules: "pow"` (`flux/ksbh/ingress.yaml`) |
| App does its own OIDC login | none; say why in a comment (`flux/nightshift/ingress.yaml`) |

Split one host into several Ingresses when paths need different rules (public `/alerts` topic vs private
rest in `flux/ntfy/ntfy.yaml`; public `/about` pages vs private app in mailarr).

## Ingress skeleton

```yaml
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: <app>
  annotations:
    ksbh.rs/modules: "sso"          # or excluded-modules, see table
spec:
  ingressClassName: ksbh
  tls:
    - hosts: [<app>.<domain>]
      secretName: <wildcard secret>   # yannis-codes | kys-dog | ksbh-rs
  rules:
    - host: <app>.<domain>
      http:
        paths:
          - path: /
            pathType: Prefix
            backend:
              service: {name: <app>, port: {number: 80}}
```

The wildcard certificates are cert-manager `Certificate`s in `flux/cert-manager/certs/` and are reflected
to all namespaces; a new domain needs a new Certificate there plus an entry in
`flux/ksbh/ingress.yaml` (`wildcard-certificates`).

## Things that live outside this repo folder

- DNS names, the login redirect and which groups may sign in come from the tfvars (`apps.names`,
  `apps.admin_names`, `apps.groups`); the file `proxmox/infrastructure.tfvars` is the user's. Ask them to
  add the name, or update `infrastructure.tfvars.example` with a placeholder and say so.
- The `sso` callback path is `/_ksbh/modules/sso/callback`; renaming a module changes the Authentik
  redirect.
- After editing `ksbh-private-networks` the proxy needs a restart: tell the user (that is a live-cluster
  action, not yours).

Allow traffic in the app's `NetworkPolicy` from namespace `ksbh` (skill `publish-app`, step 4).
