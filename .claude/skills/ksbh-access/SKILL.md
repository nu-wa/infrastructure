---
name: ksbh-access
description: Control who can reach a cluster app through the KSBH proxy with Gateway API HTTPRoutes (private-only vs public, SSO, SSO for admins only, proof of work, wildcard TLS). Use when writing or changing a route, making a site public or private, or adding a login in front of an app.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# KSBH routes and access

KSBH is the reverse proxy for cluster apps. Apps are published with **Gateway API** (`HTTPRoute`) through
the one Gateway `web` in namespace `ksbh` (`flux/ksbh/gateway-api/gateway.yaml`, class `ksbh`). The only
Ingress left is `wildcard-certificates` in `flux/ksbh/ingress.yaml`. Do not add new Ingresses. Behaviour
comes from the route's annotation and filters and from `ModuleConfiguration` objects in
`flux/ksbh/modules/`; read those files' header comments, they are the authority. The KSBH docs
(`~/dev/rust/ksbh/docs/content/docs/deployment/kubernetes/gateway-api.md`) describe every field.

## Defaults (from `flux/ksbh/modules/`)

- `private-only` is **global**: every route answers 403 to the internet unless the route opts out.
  Private networks allowed are in the ConfigMap in `flux/ksbh/modules/private-only.yaml`
  (NetBird users, management network). Forgetting the annotation closes a site, never opens it.
- Other global modules: `ban-list`, `scanner`, `rate-limit`, `robots`.
- Opt-in modules, added with an `ExtensionRef` filter on the rule: `sso` (Authentik login, everyone in
  "apps"), `sso-admins` (administrators only; for apps without accounts of their own), `pow` (proof of
  work, for public sites opened in a browser).

## What to write

| Goal | On the HTTPRoute |
| --- | --- |
| Private (NetBird/management only), no login | no annotation, no module filter |
| Private + Authentik login | `ExtensionRef` filter to `sso` |
| Private + admins only | `ExtensionRef` filter to `sso-admins` (e.g. `flux/media/sonarr/http-route.yaml`) |
| Public site | annotation `ksbh.rs/excluded-modules: "private-only"` (applies to the whole route) |
| Public + proof of work | that annotation plus an `ExtensionRef` filter to `pow` (`flux/mail/webmail.yaml`) |
| App does its own OIDC login | no module; say why in a comment (`flux/nightshift/http-route.yaml`) |
| Static files (no Service) | backendRef `{group: ksbh.rs, kind: Static, name: default}`, the only backendRef of its rule (`flux/ksbh/ingress.yaml`) |

The annotation is per route, not per rule. Split one host into several routes when paths need different
rules (public `/alerts` topic vs private rest in `flux/ntfy/ntfy.yaml`; public `/about` pages vs private
app on the mailarr host). The longest path wins.

## Route skeleton

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: <app>
  namespace: <app namespace>
  # annotations:
  #   ksbh.rs/excluded-modules: "private-only"    # only for a public site
spec:
  parentRefs:
    - {name: web, namespace: ksbh, sectionName: https-<domain>}   # https-kys-dog | https-yannis-codes | https-ksbh-rs
  hostnames: [<app>.<domain>]
  rules:
    - filters:
        - type: ExtensionRef
          extensionRef: {group: modules.ksbh.rs, kind: ModuleConfiguration, name: sso-admins}
      backendRefs:
        - {name: <service>, port: <number>}     # a number, never a named port
---
# One per host: plain HTTP goes to HTTPS (an Ingress did this by itself).
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata: {name: <app>-https-redirect, namespace: <app namespace>}
spec:
  parentRefs:
    - {name: web, namespace: ksbh, sectionName: http}
  hostnames: [<app>.<domain>]
  rules:
    - filters:
        - type: RequestRedirect
          requestRedirect: {scheme: https, statusCode: 301}
```

- Helm charts that create their own Ingress: set `ingress.enabled: false` in the HelmRelease values and
  write the route yourself (`flux/victoria-metrics/web.yaml`, `flux/media/jellyfin/http-route.yaml`).
- Certificates: the Gateway has one HTTPS listener per domain with the existing wildcard Secret in `ksbh`
  (never one certificate for all domains). A wildcard does not cover the bare domain; a bare domain that
  serves a site (`ksbh.rs`, `pitieunjob.fr`) has its own listener. A certificate in another namespace needs
  a `ReferenceGrant` there (`flux/job/ingress.yaml`). New domain: new `Certificate` in
  `flux/cert-manager/certs/` plus a listener in `gateway.yaml`.
- Check after Flux applies it: `kubectl get httproute -A` and the route's `Accepted`/`ResolvedRefs`
  conditions; a route with the annotation also has a `ksbh.rs/ModulesExcluded` condition.

## Things that live outside this repo folder

- DNS names, the login redirect and which groups may sign in come from the tfvars (`apps.names`,
  `apps.admin_names`, `apps.groups`); the file `proxmox/infrastructure.tfvars` is the user's. Ask them to
  add the name, or update `infrastructure.tfvars.example` with a placeholder and say so.
- The `sso` callback path is `/_ksbh/modules/sso/callback`; renaming a module changes the Authentik
  redirect.
- After editing `ksbh-private-networks` the proxy needs a restart: tell the user (that is a live-cluster
  action, not yours).

Allow traffic in the app's `NetworkPolicy` from namespace `ksbh` (skill `publish-app`, step 4).
