---
name: theme-an-app
description: Give a third-party app the house look (ksbh palette, fonts, night sky, glow) using theme/ and build.py, and wire the generated CSS into Flux or a VM. Use when adding or changing app styling, or when theme/build.py --check fails.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Theme an app

The look lives in `theme/`; **edit sources, never the generated outputs.** Read `theme/README.md` and the
docstring of `theme/build.py` first.

Sources: `tokens.css`, `fonts.css`, `sky.css`, `light.css`, `glow.js`, `fonts/`, and per app
`theme/apps/<app>.css`. The first comment of an app file says where the result goes:

```css
/* out: flux/media/theme/<app>.css
   asset: glow > flux/media/theme/glow.js
   Why/how this app is styled. */
@theme tokens;
@theme fonts;
@theme sky;
@theme light;     /* only if the app follows the system light/dark; otherwise it stays dark */
```
Other directives (from build.py): `@theme apps/_shared.css;`, `theme-url(city|windows|stars|stars-1..6|scene|font <file>)`,
`asset: scene > path`, `asset: font <file> > path`, `asset: glow > path`. Copy the nearest existing file
(`apps/seerr.css` Tailwind-class app, `apps/arr.css` for hotio apps, `apps/grafana.css`, `apps/forgejo.css` for a VM app).

## Steps

1. Create `theme/apps/<app>.css` with the `out:` line pointing into the owning layer's folder
   (`flux/<ns>/theme/` for cluster apps, `proxmox/vms/<role>/theme/...` for VM apps).
2. `python3 theme/build.py` writes outputs; `python3 theme/build.py --check` must print "everything is up to date"
   (it exits non-zero otherwise). Commit sources and outputs together (the user does the commit).
3. Wire the output in:
   - Cluster: add the files to a `configMapGenerator` in `flux/<ns>/kustomization.yaml` with
     `kustomize.toolkit.fluxcd.io/substitute: disabled` (see `flux/victoria-metrics/kustomization.yaml`,
     `flux/media/kustomization.yaml`), mount the ConfigMap in the pod, and make the app load it
     (hotio apps: `flux/media/theme/hotio.sh` links the CSS before the app starts; Grafana via its settings;
     Jellyfin via branding). Generated ConfigMap names are hashed, so a change rolls the pods automatically.
   - VM: the NixOS module for that VM serves the file (see `proxmox/vms/authentik/theme.nix`, `vms/harbor/theme/`,
     `vms/forgejo/custom/`); deploy with `infra update <role>`.
4. Selector fragility: prefer stable attributes; comment why unusual selectors exist (see `apps/seerr.css`).
5. Keep fonts local (assets are embedded; no external requests). Licenses are in `theme/fonts/*-OFL.txt`.

A new version of an app can break selectors: when Renovate bumps a themed app, review the theme visually
(user task) — mention it in the PR review (skill `renovate-update-review`).
