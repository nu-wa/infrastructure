---
name: debugging-cluster-readonly
description: Investigate the Kubernetes cluster, Flux and Talos without changing anything (kubectl get/describe/logs, flux status, events, Cilium, Longhorn). Use when an app is not coming up, a Flux Kustomization/HelmRelease is failing, or after a rollout to verify it.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Debugging the cluster, read-only

Only commands that read. If the cluster or kubeconfig is not reachable from your environment, say so; do not try
to fix access by editing kubeconfigs or tunnels. **Never** run: `apply`, `patch`, `edit`, `delete`, `scale`,
`rollout restart`, `annotate`, `label`, `drain`, `cordon`, `exec` into pods to change things, `flux reconcile/suspend/resume`,
`talosctl apply/upgrade/reset`, `helm install/upgrade`. If one of those is the fix, give the user the command and
preferably express the fix as a change in the repo.

**Never read Secrets**: no `kubectl get secret -o yaml/json/jsonpath`, no `describe secret` beyond names, no
`base64 -d`. `kubectl get secret -n <ns>` (names only, no `-o`) is fine to see if one exists.

## Flux

```
kubectl -n flux-system get kustomizations,helmreleases -A     # which one is not Ready, with its message
kubectl get helmreleases -A
kubectl -n flux-system get gitrepository flux-system          # is Flux on the latest commit of main
kubectl get imagerepositories,imagepolicies,imageupdateautomations -A   # image automation state
flux get all -A                                               # if the flux CLI exists: read-only listing
kubectl -n flux-system logs deploy/kustomize-controller --tail=100
kubectl -n flux-system logs deploy/helm-controller --tail=100
kubectl -n flux-system logs deploy/image-automation-controller --tail=100
```
Typical causes: a file missing from a `kustomization.yaml` (not deployed), a file listed but absent, `secrets`
Kustomization failing on a listed missing file (blocks every secret), wrong namespace in a Secret, a CRD
installed by the same set (see `flux/certificates-kustomization.yaml`), an image tag marker comment missing.

## Workloads

```
kubectl -n <ns> get pods,deploy,svc,ingress,pvc,networkpolicy
kubectl -n <ns> describe pod <pod>            # events: scheduling, image pull, probes, mounts
kubectl -n <ns> logs <pod> [-c <container>] [--previous] --tail=200
kubectl -n <ns> get events --sort-by=.lastTimestamp | tail -30
kubectl get nodes -o wide; kubectl top nodes   # top needs metrics-server; may be absent
```
- `ImagePullBackOff`: `imagePullSecrets: flux-image-update-registry-auth` present (Harbor images)? tag exists?
- `CreateContainerConfigError`: a referenced Secret/key is missing (check names only).
- Pod Security `restricted` violations show in events of the ReplicaSet: add securityContext fields.
- Connection refused/timeouts: the `NetworkPolicy` (Cilium) — compare the app's egress/ingress with
  `flux/<app>/network.yaml`; Cilium sees post-NAT addresses (see comments in `flux/nightshift/network.yaml`).
  Hubble, if enabled: `hubble observe` is read-only.
- 403 from the internet / works only on VPN: expected `private-only` (skill `ksbh-access`); proxy logs:
  `kubectl -n ksbh logs deploy/ksbh --tail=100`.
- Certificates: `kubectl get certificates,certificaterequests,orders,challenges -A`.
- Longhorn: `kubectl -n longhorn-system get volumes.longhorn.io,nodes.longhorn.io,replicas.longhorn.io`.

## Talos / nodes (user's `talosconfig`)

`talosctl --talosconfig <path> health|get members|dmesg|logs|services` are reads. Upgrades go through
`infra cluster-upgrade` (use `--plan` to look). The file path default is `~/talos-cluster/talosconfig`; never print it.

## VMs

SSH to VMs is the user's. Reads you may ask them for: `systemctl status`, `journalctl -u <unit>`, `docker ps`
(Compose services). For many problems Grafana/VictoriaLogs (hosts under `apps.names`: `vm-gr`, `vm-logs`) already has the data.

## Report

State what you checked, what you saw (names, messages — no secret values), the likely cause, and the repo change that
fixes it. Keep a clear line between "observed" and "inferred".
