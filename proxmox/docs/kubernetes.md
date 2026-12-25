# Kubernetes migration notes

This file contains Kubernetes-specific decisions and open work for replacing
the current RKE2 cluster with Talos. The host and VM migration sequence is in
[`roadmap.md`](roadmap.md). No cluster backup, Talos bootstrap, Flux bootstrap,
or workload restore has been performed.

## Current cluster and target

The current cluster is RKE2 with three server nodes and three agent nodes. The
three agent VMs each have a Micron 5100 NVMe attached directly from Proxmox.
The router's FRR currently peers with `10.15.20.20`, `.21`, and `.22` using
ASNs 64512/64513. It has learned service VIP routes `10.15.25.30/32` and
`10.15.25.110/32`. The exact current Kubernetes, RKE2, Cilium, Longhorn, CNPG,
Flux, and workload versions/configurations still need to be captured from the
running cluster and Git sources.

The checked-in `flux/` tree shows the current desired configuration more
specifically: Authentik is deployed by Helm in Kubernetes and points at the
CNPG `global-pg-rw` service, while Redis is a separate in-cluster service. This
is the current cluster state in Git, distinct from the migration target of a
fresh Authentik VM with its own database. The existing Authentik deployment
and its data are disposable; no database or persistent-data migration is
required. **ksbh is the reverse proxy**: the Flux tree deploys the custom
`nuwa24/ksbh` service with ingress class `ksbh`, and services use its ingress
resources and `sites.example.org` annotations. Caddy is a separate proxy on its own VM.
In the supplied current firewall state, public TCP 80/443 are forwarded to
ksbh's `10.15.25.110` Kubernetes LoadBalancer VIP; the Caddy VM's published
ports are not the target of those web forwards. Kong is a separate deployment
and is not either of these proxies. Flux also defines wildcard
certificates for `example.com`, `example.net`, and `sites.example.org`, plus the existing
media workloads/NFS PVC. Review these manifests before deciding what moves to
VMs and what remains in Talos.

## Metrics, logs, and CrowdSec

Flux already defines a VictoriaMetrics stack, VictoriaLogs, and a VictoriaLogs
collector. The stack config enables Kubernetes component scraping, including
CoreDNS, and has service/pod annotation-based scrape jobs. VictoriaLogs is
configured as a single in-cluster instance with a PVC and 30-day retention;
the collector writes Kubernetes logs to its service. This is desired state in
Git, not confirmation of current health or retention capacity. No CrowdSec
resources were found in `flux/`.

Router and VM logs/metrics still need a path into those backends. That path
must not make router DNS, Proxmox access, or CrowdSec protection depend on the
Kubernetes cluster being available. If CrowdSec runs in Kubernetes, use it for
cluster log acquisition, but keep an independent detection/bouncer path for
the host and router or explicitly accept that outage dependency. CrowdSec's
Kubernetes install separates detection from remediation; bouncers at the
enforcement point are required to block traffic. Its metrics endpoint can be
scraped by VictoriaMetrics.

The current certificate manifests cover `sites.example.org`, `example.net`, and
`example.com`, with wildcard certificates. The planned public path sends the
primary address on the router to ksbh, and the additional address to Caddy for
public Authentik and NetBird. Other published public hostnames go to ksbh's
private LoadBalancer VIP. Forgejo stays private: internal DNS resolves the
Flux hostname `forge.internal.example.com` to Caddy, whose private-only HTTP
and SSH routes serve workstation, cluster, and authorized NetBird clients.
The VM name `forgejo.internal.example.com` resolves directly to the Forgejo
VM. Do not add Forgejo to public DNS ingress, a public NAT forward, or ksbh.
Caddy is not a proxy hop for ksbh. Full routing and DNS decisions are in
`roadmap.md`.

Target: three Talos nodes, each both control plane and schedulable worker. Do
not create separate server-only/worker-only pools. Node VMIDs are 400–402.
The Talos OS uses a 64 GiB virtual boot disk; attach one dedicated Micron NVMe
per node for Longhorn, outside the Proxmox ZFS pool. Do not install Talos onto
the Longhorn device. Disable ballooning; use host CPU, OVMF, q35, a 4 MiB EFI
disk without pre-enrolled keys, VirtIO networking and VirtIO SCSI. Include the
QEMU guest-agent system extension and enable it in Proxmox.

Assign static addresses from the new `10.54.0.0/16` plan after choosing VLAN
subnets. Do not reuse the old node addresses automatically. No DHCP server or
router advertisements will be provided. Record physical `/dev/disk/by-id/`
identity, model, serial, and size after Proxmox reinstall. Attach each device
manually from Proxmox Node → Shell; OpenTofu does not own physical disk paths.

During Talos maintenance mode, inspect both disks with `talosctl get disks
--insecure --nodes <node-ip> -o yaml`. Verify the virtual boot disk and
attached NVMe by stable identity before choosing `talos.install_disk` or a
Longhorn selector. The current config example uses `/dev/sda` as an install
candidate; never trust that guessed name without confirming the guest output.

## Storage and restore

The deployed Longhorn manager is v1.10.1 and the listed volumes use the V1 data
engine. The earlier `full` SystemBackup is stale and is not the migration
recovery point; old backups have been deleted. No CNPG scheduled or completed
database backups were present in the supplied inventory. Once the repository
configuration is ready, create a new recovery set before running the migration
plan. Use a compatible Longhorn version for the initial restore, validate each
backup and the restore path, and upgrade Longhorn separately after restored
workloads are stable.

Longhorn SystemBackup stores Longhorn resources and can trigger volume backups
according to `volumeBackupPolicy`; use `always` here so this backup run creates
fresh volume backups. It does not back up Kubernetes Secrets, Git manifests, or
make database backups application-consistent. Verify SystemBackup state is
`Ready`, verify a recent volume backup for each required Mailu claim, and test
the restore path. Keep this backup set off the old worker NVMes and independently
readable. Volume-level restore and system-resource restore are separate steps.
Longhorn's documented upgrade path only permits minor-by-minor upgrades from
v1.5 onward and does not support downgrades; its system restore does not support
cross-major/minor restore except for upgrade failures.

For the filesystem-based V1 data engine, Talos 1.10+ uses a `UserVolumeConfig`
to format/mount a selected data disk under `/var/mnt/longhorn`; expose it to
Kubelet with `extraMounts` and shared mount propagation. Since Proxmox presents
the directly attached host disk through VirtIO SCSI, select it using Talos's
reported transport and stable model/serial rather than assuming NVMe transport.
Longhorn V2 has additional raw-device, IOMMU, huge-page, and kernel-module
requirements; do not select V2 without checking the actual node capabilities
and current source engine.

Mailu and Roundcube are the only Kubernetes application data that must survive.
Both PostgreSQL databases (`mailu` and `roundcube`) live on the shared CNPG
`global-pg` cluster, whose primary and WAL data use separate Longhorn volumes.
In the supplied inventory these are the `postgres` 128 GiB primary volume and
the `pvc-0efa8ad1-bd94-414f-af84-9bfe38c66b95` 25 GiB WAL volume; confirm the
names again when taking the backup.
Because CNPG had no scheduled or completed backups in the supplied inventory,
take and verify database-consistent dumps or another supported CNPG recovery
copy for both databases; also retain the cluster data/WAL volume backups until
restoration is proven. Preserve the Mailu secrets/certificates and every
currently bound Mailu PVC, especially Dovecot mail storage. Restore the
manifests/secrets from their Git/SOPS sources. Other Kubernetes application
data, including the old Authentik deployment, is disposable; Authentik will be
a fresh VM instance.

The NFS media export is empty and has no file contents to migrate. Router state
showed NFS TCP 2049 between nodes and `10.15.10.230`, so identify which retained
workloads still mount the export before deciding whether to recreate the empty
share. It is not part of the Mailu/Roundcube data backup.

### Moving volumes through Garage (tested in the lab)

`lab/apps/longhorn-test.sh` backs a volume up to Garage, copies the bucket to the PC, removes Longhorn, uploads the copy, restores, and compares checksums. It passed with Longhorn 1.10.1 on one Talos 1.14 node with dummy data. It does not cover CNPG, several nodes, or your real volumes.

- Every Talos node needs the `iscsi-tools` and `util-linux-tools` extensions and `vms/talos/longhorn.yaml`; set Longhorn's `defaultDataPath` to `/var/mnt/longhorn`. All-role nodes also need `vms/talos/control-plane-workloads.yaml`.
- **The new Garage must have a bucket with the old bucket's name.** The system backup records it. The access key may differ.
- Longhorn refuses an `AWS_CERT` value that ends in a newline (only needed for a private CA).
- Label `longhorn-system` with `pod-security.kubernetes.io/enforce=privileged`.
- Copy through the S3 API (`rclone sync`, then `rclone check`), before the old host is wiped.
- Create each claim's namespace before the `SystemRestore`.

## Cilium, BGP, and service addresses

The supplied Cilium BGP manifest uses local ASN 64513 and peer ASN 64512. The
router currently advertises nine prefixes to each node (seven local networks
and two learned service VIPs); do not remove those exports based on the earlier
proposed no-export policy. Confirm current Cilium acceptance, route use, FRR
filters, and actual service advertisements before changing the policy.

The current Cilium example selects nodes labeled `usage=worker`, peers with
`10.15.20.254`, and advertises `LoadBalancerIP` addresses selected by a label.
The target has three schedulable Talos control-plane nodes, so update BGP's
node selector to include all three target nodes and use the peer address from
the final network plan. The live cluster uses Cilium LB IPAM: pool
`external-lb-ip-range` spans `10.15.25.10` through `10.15.25.250`, and its
`IPsUsed` count is two, matching the two live LoadBalancer Services. The pool
has no Service selector, so it is not restricted to Mailu and ksbh. For the
target, create a pool in the final services subnet that covers the reserved
VIPs; consider limiting its blocks and Service selector to the intended
Services. Their Helm values already request explicit IPs. BGP advertises
assigned Service VIPs but does not assign them. Use explicit Service labels
for the target BGP advertisement: the current dummy `NotIn` selector matches
every Service. Keep the `advertise=bgp` label on the `CiliumBGPAdvertisement`
itself for the peer family's advertisement selector; that selector is separate
from the Service selector. Keep router gateways at `.254`; do not allocate VMs
from the service VIP pool.

The selected Talos Pod CIDR is `10.42.0.0/16`, Service CIDR is
`10.43.0.0/16`, and cluster DNS Service IP is `10.43.0.10`. These preserve the
values explicitly configured in the current RKE2 cluster; they are not
universal Kubernetes defaults. They are stored as Talos tfvars inputs, checked
against routed subnets, and rendered into Talos config. Talos leaves CNI
installation to Cilium and points Kubelet at the configured cluster DNS IP.

A **Service VIP** is an external `LoadBalancer` IP for a Kubernetes Service.
Cilium advertises that IP as a route to the router over BGP, so clients can
reach the service without routing to a particular pod or node. It is separate
from a `ClusterIP`, which is an internal virtual IP allocated from the Service
CIDR, and from the Pod CIDR. The current RKE2 VIPs are Mailu `10.15.25.30` and
ksbh `10.15.25.110`. The example target reserves `10.54.25.30/32` for Mailu
and `10.54.25.110/32` for ksbh in the `10.54.25.0/24` services subnet; replace
these examples if the final network plan assigns different addresses. Keep
this exact VIP set aligned across the target Cilium LB IPAM pool and Service
requests, Cilium's BGP Service selector, and `bgp.service_prefixes` in private
tfvars (used by the router's FRR prefix filter, maximum-prefix limit, and
firewall allowlist), plus any router DNAT or DNS records. Keep ksbh's public
TCP 80/443
forwards pointed at its target VIP. Confirm Mailu's required public mail ports
and MX records separately; a learned route alone does not create public NAT.

The API endpoint is `https://kubernetes.internal.example.com:6443`, resolved
by internal DNS to the Talos control-plane VIP. Talos config sets this as the
cluster endpoint, adds both the hostname and VIP to the Kubernetes API
certificate SANs, and advertises the VIP on each control-plane node. The API
VIP does not depend on Caddy or any workload in the cluster. Administrators
can reach TCP 6443 and the Talos API on TCP 50000 directly over the NetBird
Talos resource; Tech reaches the API through the workstation jump host, and
Kubernetes RBAC remains closed to Tech until approved namespaces are selected.
RKE2's TCP 9345 is not a Talos port and should not be carried forward.

## Flux and egress policy

Flux bootstraps from the independent administrator kubeconfig and continues
using its Kubernetes service account/RBAC and Forgejo deploy key. Do not use
human OIDC tokens or SSH certificates for controller authentication. Verify
Flux reconciles while Authentik is unavailable.

Squid currently restricts pod access to external destinations, and existing
Flux/cert-manager/Mailu configuration contains proxy settings. Retire Squid
only after inventorying effective proxy settings for every retained workload
and implementing Cilium egress policy. Use default-deny egress per workload or
service account, allow CoreDNS to the approved router resolver over UDP/TCP 53,
and use Cilium DNS-aware FQDN rules only where appropriate. Shared CDN/provider
domains can broaden access; DNS-aware rules are not TLS/URL filtering. Account
for node/host-network traffic separately, including image pulls, Talos bootstrap
and upgrades, time sync, DNS, and registry access. Keep a rollback path until
allowed destinations and expected denies pass validation.

Map dependencies for Flux Git/Helm/OCI sources, image automation, cert-manager
and OVH ACME, Mailu update feeds and SMTP, plus each retained workload's APIs.
The old proxy allowlist included broad shared-provider suffixes and entries
that mixed domains and ports; do not translate it wholesale. Apply policies
next to their workloads in the existing Flux structure, then validate policy
selectors and behavior with Hubble in a controlled environment before removing
proxy configuration.

## Authentication and recovery

Human Kubernetes access uses Authentik OIDC through `kubectl oidc-login`.
Authentik administrators map to `authentik:administrators` and receive
cluster-admin; Tech has no Kubernetes RBAC while `technical_namespaces` is
empty. Family and friends receive no cluster access. Administrators connect
directly over NetBird to the API VIP; Tech can reach the endpoint from the
workstation jump host but still needs an approved namespace role before
`kubectl` access succeeds. Since the OIDC callback listens on
`localhost:8000`, Tech must open an SSH local forward for that port when
running the login flow from the workstation shell, for example
`ssh -L 8000:127.0.0.1:8000 <workstation>`. Flux keeps its independent
service-account/RBAC and Forgejo deploy-key identity.

For a human client, create a personal kubeconfig with the cluster CA and API
endpoint. From `proxmox/`, run `nix build .#talos-access`; with `KUBECONFIG`
pointing to that file, execute `./result/configure-kubectl`. The helper adds
the Authentik exec login and context; it does not supply the CA or cluster entry
itself.

Keep the Talos client configuration and cluster secrets in the password
manager as the break-glass path. They let an administrator reach the Talos API
on TCP 50000 and issue a replacement administrative kubeconfig if Authentik is
unavailable. The configured Talos admin kubeconfig certificate lifetime is
24 hours, so treat that kubeconfig as temporary and renew it from the Talos
client configuration when needed. Do not rely on an expired kubeconfig as the
recovery credential. Rehearse the Talos API recovery path before migration and
verify Flux still reconciles while Authentik is unavailable.

## Kubernetes decisions to close

- [ ] Capture deployed RKE2, Kubernetes, Cilium, Longhorn, CNPG, and Flux versions.
- [ ] Inventory all currently bound Mailu PVCs and secrets/certificates;
  prepare and verify recovery copies of the CNPG `mailu` and `roundcube`
  databases and their shared cluster/WAL volumes.
- [ ] Choose the Longhorn version compatible with v1.10.1 SystemBackup/V1
  volumes; verify fresh volume backup and system restore paths independently.
- [x] Select Talos Pod CIDR `10.42.0.0/16`, Service CIDR `10.43.0.0/16`, and
  cluster DNS IP `10.43.0.10`; configure them as tfvars inputs and render them
  into Talos machine config.
- [x] Choose static node addresses/VLAN and control-plane endpoint/VIP; the API
  endpoint DNS name resolves to the VIP and appears in the Kubernetes API
  certificate SANs.
- [x] Select human Kubernetes access: Authentik OIDC, cluster-admin for
  administrators, no Tech RBAC until namespaces are explicitly selected, and
  no Family/Friends cluster access. Keep Talos API recovery independent; the
  generated Talos admin kubeconfig has a 24-hour certificate lifetime.
- [ ] After bootstrap, verify administrator OIDC login over NetBird, Tech's
  workstation path and namespace denial, and kubeconfig renewal through the
  Talos API while Authentik is unavailable.
- [ ] Choose the LoadBalancer pool and BGP policy; update the BGP selector for
  all three schedulable Talos nodes. Reserve stable Mailu and ksbh VIPs from the
  services subnet, configure Cilium LB IPAM and explicit Service IP requests,
  and advertise only explicitly labeled Services. Keep the pool, Service
  requests, BGP selector, router `bgp.service_prefixes` filters, public NAT,
  and DNS aligned. The current BGP Service selector matches every Service.
- [ ] Decide whether Longhorn remains the storage engine and confirm one
  dedicated NVMe per Talos node.
- [ ] Inventory all Cilium selectors, BGP advertisements, and router export
  dependencies before changing current routing.
- [ ] Define CNPG restore for Mailu and Roundcube and Flux bootstrap order;
  create a fresh Authentik instance on its VM.
- [ ] Map Squid consumers and replace their proxy dependency with tested Cilium
  policies before retiring the old proxy.
- [ ] Confirm how the Kubernetes-hosted reverse proxy, if selected, remains
  reachable during cluster bootstrap and outage recovery.
