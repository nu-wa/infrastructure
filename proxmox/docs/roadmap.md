# Proxmox rebuild roadmap

Status: production migration remains pending. The repaired local router image
built and passed QCOW2 and read-only root-filesystem checks. Checks are recorded separately from
runtime lab results; no production restore or cutover is claimed.

This is a cold rebuild, not a live migration. Finish and review the repository
configuration first, then create and retrieve verified backups before running
the migration plan or wiping the Proxmox host. Install Proxmox VE 9, configure
the host, create the router and workstation, then use the workstation to create
the remaining VMs. Local Proxmox lab setup and testing are in
[`lab.md`](lab.md); Kubernetes details are in [`kubernetes.md`](kubernetes.md).

## Decisions

- The routing topology is selected: Proxmox owns the primary and additional
  public IPv4 addresses; selected inbound traffic is DNATed through the router;
  all VM internet egress and inter-VLAN traffic uses the router; Proxmox host
  egress stays on its direct Hetzner uplink. Same-VLAN VM traffic is switched
  locally by the bridge. Public IPs answer ICMP echo for reachability checks.
- The router uses `.254` on each client subnet as the requested gateway and DNS
  address convention. DHCP and IPv6 router advertisements are disabled.
  Concrete CIDRs, VLAN IDs, addresses, interface names, and public IPs in
  `infrastructure.tfvars.example` remain examples to replace in private tfvars.
- Keep every address, VLAN, VM name/ID, resource size, and service setting in
  the central tfvars inputs. `infrastructure.tfvars.example` is a baseline of
  examples, not the final network design. The real `infrastructure.tfvars` will
  be SOPS-encrypted by the user; do not edit SOPS files or rules.
- VM IDs: 100 router, 200 workstation, 300 reverse proxy, 301 Authentik,
  302 NetBird, 303 Garage, 304 Forgejo, 305 Forgejo runner (`cocaine`),
  306 Harbor, 307 NFS/media, 308 CrowdSec, and 400–402 Talos.
- Do not recreate VMs 111 (`backup`), 410 (`mc-glephmerde`), or 420 (`beefy-ws`).
- Reinstall the host manually through Hetzner KVM/recovery. Create router 100,
  then workstation 200. Continue from the workstation after confirming access.
- Use host CPU for most guests. Do not add CPU limits yet. Disable memory
  ballooning for Talos. Keep QEMU guest agent enabled for NixOS guests and add
  its Talos system extension. Install zsh and Neovim on NixOS VMs.
- Keep WireGuard only as the Proxmox host recovery path. Use NetBird for
  router-based remote access. Proxmox keeps its public address/default route
  and a default-deny host firewall so host SSH and GUI access can survive
  router failure from the workstation on the management VLAN or through the
  host recovery tunnel. Permit the router's management address and authorized
  NetBird administrators; do not provide other guest VLANs direct host access.
  Hetzner KVM/rescue remains the fallback if host networking fails.
- Public ingress is selected: the primary public IP serves ksbh on TCP 80/443;
  the additional public IP serves Caddy on TCP 80/443 for Authentik and NetBird.
  NetBird STUN UDP is forwarded to its VM. Forgejo stays private behind
  Caddy/NetBird, including its TCP 2222 SSH endpoint. Other public services are
  not exposed by default. LAN and NetBird clients should use the same public DNS
  names for published services and reach them through router hairpin NAT where
  their traffic is routed through the lab.
- Keep CNPG for Kubernetes workloads. Authentik runs with its own PostgreSQL
  on VM 301. Decide Kubernetes database/data restoration separately in
  `kubernetes.md`.
- Prepare CrowdSec on VM 308 in detect-only mode. It reads that VM's SSH journal
  and records detections; do not install bouncers or apply blocks. The example
  tfvars now exports successfully and enrolls CrowdSec for Authentik LDAP login
  by the `administrators` group. The copied tfvars still contains placeholders,
  including sample public IPs and recovery keys; replace them with actual values
  and encrypt the private tfvars before provisioning. Verify login and
  detections after deployment.

## Decisions from 2026-12-11 (these override older text below)

- Some friends get VM shell access, through the workstation. No `sudo` there. Some may also manage, and possibly create, their own VMs in Proxmox; those VMs are always enrolled in NetBird and Authentik.
- SSH login uses NetBird SSH if it works with the free self-hosted edition, replacing step-ca certificates. Works in the lab (see lab.md). Admin keys and per-VM recovery accounts stay. The Linux accounts still need to exist on each VM.
- Own `sudo` keeps Authentik password plus one-time code.
- Caddy's own additional IPv4 is already bought at Hetzner and not yet in use. LDAPS on it is reachable only from internal networks and NetBird. The lab has no second address, so those router rules are untested there.
- Software budget: at most 10 EUR a month. No paid NetBird or Authentik features.
- Backups go to the existing Hetzner Storage Box: Mailu and Roundcube, Forgejo, Authentik and NetBird, Harbor and Garage. The Box is small; another target comes later.
- Mail stays here. Live Flux gives Mailu its own LoadBalancer address (`10.15.25.30`, `externalTrafficPolicy: Local`), so the new network must forward mail ports from the primary public IPv4 to that address without hiding the sender's address.
- Friends hop through the same workstation, so deploy secrets there are encrypted at rest: the age key is a passphrase-protected age file, unlocked once per `infra` command and held only in memory (not built yet). The workstation's SSH key to the guests gets a passphrase too. This does not protect against an attacker who already has root there while you deploy.
- NetBird is the access path to every machine. Recovery keys, recovery accounts and the host WireGuard tunnel stay on every machine for when Authentik or NetBird is down, and must not depend on either.
- New VMs for friends are created by the administrator (config line plus CLI), not self-service. Friends may start, stop and use the console of their own VMs.
- Live Flux schedules Mailu and other workloads only on nodes labelled `usage=worker`. The new Talos nodes need that label, or the affinity must change.

## Existing host and VM inventory

Snapshot supplied 2026-11-04. Resource figures are configured limits and
virtual disk sizes, not measured usage or actual ZFS consumption.

| VMID | Name | State | vCPU | RAM | Virtual disk(s) | Migration note |
| ---: | --- | --- | ---: | ---: | --- | --- |
| 101 | opnsense | running | 8 | 8 GiB | 32 GiB | Replace with NixOS router 100 |
| 110 | workstation | running | 14 | 16 GiB | 192 GiB | Replace with workstation 200 |
| 111 | backup | stopped | 6 | 8 GiB | 512 GiB | Do not recreate |
| 210 | minio | stopped | 6 | 8 GiB | 512 GiB | Unused; do not recreate |
| 211 | nginx | running | 4 | 2 GiB | 16 GiB | Unused old VM; do not recreate |
| 212 | harbor | running | 4 | 8 GiB | 192 GiB | Preserve app, database, registry, and secrets |
| 213 | squid | running | 2 | 2 GiB | 32 GiB | Retire after Kubernetes egress replacement |
| 214 | caddy | running | 4 | 1 GiB | 64 GiB | Existing proxy; target proxy design may replace it |
| 215 | garage | running | 4 | 4 GiB | 512 GiB | Preserve metadata, keys, and objects |
| 220 | forgejo | running | 4 | 4 GiB | 128 GiB | Preserve repository and PostgreSQL data together |
| 221 | forgejo-runner | running | 12 | 16 GiB | 512 GiB | Privileged Docker jobs are host-level access |
| 230 | nfs | running | 2 | 2 GiB | 32 GiB + 2 TiB | Media/NFS data and consumers need inventory |
| 410 | mc-glephmerde | stopped | 12 | 32 GiB | 128 GiB | Do not recreate |
| 420 | beefy-ws | stopped | 6 | 16 GiB | 1.4 TiB | Do not recreate |
| 500–502 | RKE2 servers | running | 4/6/6 | 8 GiB each | 64 GiB each | Replace with three all-role Talos nodes |
| 520–522 | RKE2 agents | running | 12 each | 32 GiB each | Direct-attached 960 GB Micron devices | Retire after verified data/cluster plan |

Host hardware reported: AMD EPYC 7401P, 24 cores/48 threads, 192 GiB RAM, eight
1 TB NVMe SSDs. `main_pool` reported 3.37 TiB total, 1.28 TiB used, 2.00 TiB
available; verify the ZFS layout after reinstall. The six currently running
RKE2 nodes have 120 GiB of configured RAM, so do not treat the old 192 GiB
configured guest total as measured memory demand.

## Target guests and starting resources

All target values belong in the central tfvars example. These sizes are initial
estimates, not commitments; use measured peaks before changing them.

| VMID | Name | Role | vCPU | RAM | Disk plan |
| ---: | --- | --- | ---: | ---: | --- |
| 100 | router | NixOS routing, firewall, Blocky DNS, NetBird routing peer | 4 | 4 GiB | 32 GiB |
| 200 | workstation | Headless NixOS administration; Nix, mise, `talosctl`, Kubernetes tools | 4 | 6 GiB | 128 GiB |
| 300 | proxy | User's reverse proxy; deployment location TBD | 2 | 2 GiB | 32 GiB |
| 301 | authentik | Authentik and local PostgreSQL | 4 | 6 GiB | 64 GiB |
| 302 | netbird | Self-hosted NetBird control plane | 2 | 2 GiB | 32 GiB |
| 303 | garage | S3-compatible storage | 4 | 4 GiB | 512 GiB |
| 304 | forgejo | Forgejo and PostgreSQL | 4 | 4 GiB | 128 GiB |
| 305 | cocaine | Forgejo Actions runner | 8 | 12 GiB | 512 GiB |
| 306 | harbor | Harbor, PostgreSQL, Redis | 4 | 8 GiB | 192 GiB |
| 307 | nfs | NFS/media server | 2 | 2 GiB | 32 GiB OS + 2 TiB data |
| 308 | crowdsec | CrowdSec SSH detection only | 2 | 4 GiB | 32 GiB |
| 400–402 | talos-01–03 | Three control-plane nodes, also schedulable workers | 12 each | 32 GiB each | 64 GiB OS disk + one dedicated Micron NVMe each |

The estimate is 76 vCPU and 150 GiB RAM including three Talos nodes, leaving
headroom for the host and ZFS. Talos NVMe devices are dedicated to Longhorn and
must remain outside the Proxmox ZFS pool. OpenTofu creates Talos VMs and their
virtual boot disks; attach each physical NVMe manually from Proxmox Node → Shell.
Record and verify stable disk IDs and Talos guest identities before installing.
Use OVMF, q35, 4 MiB EFI disk without pre-enrolled keys, host CPU, fixed memory,
VirtIO networking, and VirtIO SCSI for Talos. Keep the OS disk at `scsi0` and
the data device at `scsi1`; never install Talos onto the Longhorn device.

## Network and access plan

The topology is selected; numeric network values are not. `infrastructure.tfvars.example`
uses sample CIDRs, VLAN IDs, and addresses only. Replace them in private tfvars.
Keep the requested `.254` router/DNS address convention when choosing each
client subnet, and reserve host, workstation, router, VM, service VIP, and
host-router transit addresses without overlap.

All VM internet egress, inter-VLAN traffic, and public ingress pass through the
router. Same-VLAN VM traffic is switched locally by the Proxmox bridge and does
not cross the router; enforcing routing for every east-west flow would require
per-VM isolation or a different VLAN design. The Proxmox host keeps its own
direct Hetzner default route and independent WireGuard recovery interface. Its
default-deny firewall allows management from the workstation,
the router's management address, and authorized NetBird administrators, plus
the recovery tunnel; it forwards only configured public ports to the router.
If the router is down, the host remains reachable from the workstation and
through its independent WireGuard recovery tunnel. Public SSH/GUI allowlists
are empty in the example. The host responds to public ICMP echo; this checks
host reachability, not whether a proxied application is healthy.

| Flow | Path | Intended result |
| --- | --- | --- |
| Public internet → primary IPv4 TCP 80/443 | Proxmox DNAT → router transit alias → router DNAT → ksbh VIP | Kubernetes ingress on the primary address |
| Public internet → additional IPv4 TCP 80/443 | Proxmox DNAT → router transit alias → router DNAT → Caddy VM | Caddy serves Authentik and NetBird, independently of Kubernetes |
| Public internet → additional IPv4 UDP STUN port | Proxmox DNAT → router → NetBird VM | NetBird peer connectivity; Caddy does not proxy this UDP traffic |
| VM → internet | VM subnet → router firewall/NAT → Proxmox host → Hetzner uplink | Router enforces guest egress policy; host does not route guest traffic directly |
| VM → VM on another VLAN | Source VLAN → router firewall → destination VLAN | Router enforces inter-VLAN policy |
| VM → VM on the same VLAN | Proxmox VLAN bridge | Local L2 switching; router policy does not see this flow |
| LAN or NetBird client → published public DNS name | Router hairpin DNAT when the route traverses the lab | Same public hostname works inside and outside; access still follows service and NetBird policy |
| Internet → either public IP ICMP echo | Proxmox host firewall | Host answers ping for basic reachability checks |

NetBird-connected clients can use the public Authentik and NetBird names and
other published service names. Remote clients normally reach public IPs over
their local internet connection; clients whose NetBird policy routes traffic
through the lab use the router hairpin path. Private VM access remains governed
by NetBird group/resource policies and the VM access matrix below.

NetBird should use its current **Networks** model with explicit groups and
default-deny resource policies. NetBird documents network resources and
routing peers as the supported design; legacy Routes are deprecated for new
setups. Routing peers forward traffic to private networks, but DNS and policy
must also be configured. A NetBird route for the private subnet does not
change a public DNS answer into a private route.

Use public DNS for published names. Clients outside the network can use the
public addresses directly; LAN clients use router hairpin NAT to reach those
same addresses. NetBird clients can use the same public names and addresses;
traffic follows their normal route, or hairpins through the router when their
NetBird policy routes it there. Scope hairpin rules to the published services
and intended inside networks. NetBird's STUN service uses public UDP 3478 and
is forwarded by the router to the NetBird VM. Keep NetBird OIDC and DNS
reachable through an independently bootstrappable path.

### DNS resolver options

The router answers internal/VPN client DNS on its `.254` address in each client
subnet; exact addresses and subnets in the example remain editable. Public
`example.com` records continue resolving normally. Public records under
`internal.example.com` may point to private addresses; DNS is not access
control. Avoid copying old Unbound overrides wholesale. Requirements are
file-based configuration in Git, Prometheus metrics, query logs that can be
exported, and no DHCP. The Flux repository already deploys VictoriaMetrics for
metrics and VictoriaLogs plus a log collector for Kubernetes logs. Those are
possible destinations for router/VM logs, subject to adding a collector path
from outside the cluster. VictoriaMetrics does not store logs; VictoriaLogs
is already present for that purpose.

| Option | Git-managed configuration | Metrics, logging, and tradeoff |
| --- | --- | --- |
| Unbound | Native config files and local zones | Recursive DNSSEC validation; stats are available via `unbound-control`, so Prometheus needs an exporter. Logs need a separate shipper/parser. |
| dnsmasq | Native config files and hosts records | Lightweight forwarder/cache; Prometheus needs an exporter. Logs need a separate shipper/parser. |
| Blocky | YAML config, rewrites, and upstream rules | Has a built-in Prometheus endpoint and query logging; forwards to upstream resolvers and adds filtering features if wanted. |
| CoreDNS | Corefile plus hosts or zone files | Built-in Prometheus metrics and query logging; flexible forwarding and local zones. Not a full recursive DNSSEC validator, so it fits if forwarding is acceptable. |
| Technitium DNS | GUI/API-oriented management with zone data | Broad recursive and authoritative features, but no native Prometheus endpoint or Git-first config workflow identified; needs more automation/exporter work. |

Use Blocky on the router. Its NixOS service module keeps settings in Git,
supports local host mappings, exposes Prometheus metrics, and can emit query
logs to the service journal. Forward queries to configurable upstream
resolvers; this trades Unbound's recursive DNSSEC validation for a forwarding
resolver with integrated metrics. Keep Blocky independent of Kubernetes so
bootstrap DNS remains available. It does not provide DHCP.

Sources: [Unbound manual](https://unbound.docs.nlnetlabs.nl/),
[dnsmasq manual](https://thekelleys.org.uk/dnsmasq/docs/dnsmasq-man.html),
[Blocky configuration](https://github.com/0xERR0R/blocky/blob/main/docs/configuration.md),
[CoreDNS plugins](https://coredns.io/plugins/),
[CoreDNS Prometheus metrics](https://coredns.io/plugins/metrics/),
[Technitium DNS help](https://technitium.com/dns/help.html).

### Public proxy and bootstrap dependencies

The Proxmox host owns its primary public IPv4 and the additional public IPv4.
Do not assign a Hetzner virtual MAC to a VM: both addresses are assigned on the
host and use NAT. Hetzner supports NAT with Proxmox; a virtual MAC is needed
when bridging an additional single IP directly to a VM. The host DNATs selected
traffic over the private host-router transit link, using a
distinct router transit alias for each public-IP role so the router can tell
the addresses apart. The router performs the final DNAT to the service. This
keeps guest ingress and egress behind the router while the host retains its
direct default route. The transit prefix must have room for the host, router,
and ingress aliases; its sample values remain editable.

Public DNS for Kubernetes-hosted names points to the Proxmox primary IPv4.
The host forwards TCP 80/443 to the router, and the router forwards them to
ksbh's private Kubernetes LoadBalancer VIP. Public DNS for
`authentik.example.com` and `netbird.example.com` points to the additional
IPv4; the host and router forward TCP 80/443 to Caddy. Caddy serves only those
two public hostnames; unknown hosts receive 404. These two VMs remain reachable
during a Kubernetes outage, assuming the host, router, Caddy, and service VMs
are running. Router or host failure still interrupts public access; host
WireGuard is the separate recovery path.

Forward NetBird STUN UDP 3478 from the additional public address through the
host and router directly to the NetBird VM. Caddy handles NetBird's
HTTP/HTTPS, gRPC, and WebSocket traffic; it does not proxy STUN UDP. Router
hairpin NAT sends LAN clients using public DNS to the same services. Remote
NetBird clients can use the same public names: their packets use the public
route unless NetBird routes them through the homelab, in which case router
hairpin NAT applies.

Forgejo is private. Do not publish its web or SSH ports through either public
IPv4 address or add it to ksbh ingress. Blocky resolves each VM's configured
name under the internal domain to that VM's private address; it also resolves
Talos node names and Caddy proxy aliases from the same variables. The existing
Flux URL uses `forge.internal.example.com`; Blocky resolves it to Caddy, whose
private-only HTTPS and TCP 2222 routes reach Forgejo. The direct VM name
`forgejo.internal.example.com` resolves to Forgejo. Caddy remains the trusted
proxy for the private LDAPS route to Authentik; ksbh receives direct client
traffic from the router DNAT path and does not depend on Caddy's forwarded
headers.

Caddy terminates TLS for its Authentik and NetBird public hostnames and obtains
certificates through OVH DNS-01, which creates temporary TXT records without
setting A/AAAA records. Configure ksbh's certificates in Kubernetes. Keep the
Kubernetes API on private TCP 6443 at the Talos control-plane VIP, and retire
RKE2's supervisor port 9345. Talos API access uses private TCP 50000.

Authentik is needed for NetBird OIDC. Keep a direct private recovery path to
the Authentik VM that does not require Authentik, NetBird, DNS, Kubernetes, or
either proxy. Review old public mail/game forwards separately; do not copy them
by default.

## Service migration notes

- **Router:** Replace OPNsense with NixOS. Existing evidence confirms WAN
  transit `10.14.1.2`, old `10.15.x` networks, old router WG `10.15.3.2/24`,
  three `/32` peers, UDP 51820, FRR ASNs 64512/64513, and service VIP routes.
  These are source facts only; do not carry them into the new network without
  review. Old Unbound runtime was recursive with no forward zones, but overrides,
  Python module behavior, and DNSSEC policy were not fully inspected. OPNsense
  rules were broad in several VLANs; translate purposes, not generated PF rule
  expansions. Inventory remaining aliases, enabled services, public forwards,
  DHCP/NTP use, and custom scripts before retirement.
- **Proxy/ksbh:** ksbh remains the custom reverse proxy in the Kubernetes Flux
  tree; Kong is separate. VM 300 runs Caddy for public Authentik and NetBird
  while Kubernetes is unavailable. Public TCP 80/443 on the primary address
  goes to ksbh; the additional address goes to Caddy. Other published public
  hostnames should go to ksbh. Keep Forgejo behind Caddy's private-only HTTP
  and SSH routes; do not publish Forgejo through ksbh or a public port forward.
  The old Caddy config proxied RKE2 TCP 6443/9345. Keep Kubernetes API access
  direct to the Talos VIP; RKE2's supervisor port 9345 is not used by Talos.
  Keep OVH credentials and certificate state outside Git and the Nix store.
  Rotate credentials disclosed during planning.
- **Authentik:** Target VM 301 includes its own PostgreSQL; do not put its DB in
  CNPG. The current Kubernetes Helm deployment and its data are disposable;
  create a fresh Authentik instance on VM 301. No Authentik database/data
  migration is required. Authentik LDAP/SSSD, TOTP-backed human binds, the
  local bootstrap account, per-VM recovery keys, and step-ca SSH certificates
  are the selected VM access design; see Authentication and account design.
- **NetBird:** Target VM 302 is self-hosted; NetBird Community with Authentik
  OIDC was the selected candidate. Keep Proxmox host WireGuard as the recovery
  path; router/client access uses NetBird. Use explicit
  group/resource policies, not the initial allow-all policy. Document required
  public management, signal, relay, and STUN endpoints after selecting current
  versions and topology.
- **Garage:** Tar the Compose-mounted `/var/lib/private/garage.toml` and
  `/var/lib/garage` data, then restore them on VM 303. Keep the archive
  encrypted/off-host and verify Garage can read its metadata, keys, and objects
  before retiring the old service.
- **Forgejo:** Existing VM uses Forgejo 15.0.2 rootless and PostgreSQL 16.11.
  Data paths are `/srv/containers/forgejo/forge/data` and
  `/srv/containers/forgejo/postgres`; preserve data, generated config, and
  credentials together. Keep its web and SSH endpoints private behind Caddy
  and NetBird; do not create public forwards or a ksbh ingress. Keep PostgreSQL
  private to its Compose network. Confirm image digest and database credentials
  before rebuilding.
- **Runner:** Existing runner path is `/srv/forgejo-runner-cocaine`, capacity 4,
  with Docker socket, privileged jobs, cache, runner identity, and registry
  credentials. Treat workflows as host-level access. Decide whether to restore
  or re-register it after Forgejo and repository permissions are ready.
- **Harbor:** Preserve Harbor 2.13.3, PostgreSQL 13, Redis 7.0, the full data
  directory and `secret/`, generated `common/config`, credentials, and external
  network. Obtain a coordinated PostgreSQL logical backup and Redis state while
  the old containers still exist. Restore and validate the combined stack on an
  isolated VM before cutover; do not start against empty data directories.
- **NFS/media:** The NFS media export is empty, so it has no file contents to
  migrate. Current Kubernetes NFS usage was observed on TCP 2049; map the
  remaining consumers before deciding whether to recreate the empty export.
- **Squid:** Retire only after each retained Flux/workload consumer has a tested
  Cilium egress policy or another explicit design. Do not remove proxy env vars,
  DNS compatibility names, or TCP 3128 access before consumers migrate.
- **CrowdSec expansion (deferred):** The initial VM configuration reads only
  its own SSH journal and records detections. It has no bouncer, block action,
  remote log forwarding, dashboard, or metrics export. Add other log sources or
  enforcement only after choosing their scope and explicitly planning how they
  should behave during outages. The Flux tree currently has no CrowdSec
  resources.
- **MinIO/Nginx:** User confirmed both are unused; do not recreate. This does
  not authorize stopping/deleting the old VMs before the host rebuild.

## Authentication and account design (selected)

Use one Authentik account per person. Authentik groups grant application and
infrastructure roles. Keep Flux credentials and Talos recovery credentials
independent of human SSO.

Listed NixOS VMs use Authentik LDAP through SSSD for human accounts. The
configurable `access.ldap.login_group` (currently `linux-users`) is the required
global gate for LDAP-backed Linux accounts and SSH certificate issuance;
explicit per-VM `login_groups` and `sudo_groups` map the existing role groups
to each VM's login and sudo access. Administrators may log in
and use sudo on all enrolled VMs. Tech may log in and use sudo on the
workstation, log in without sudo on NFS, and cannot log in elsewhere. Family
and friends have no VM shell access. VM SSH disables password authentication
and root login. step-ca on the Authentik VM issues one-hour SSH user
certificates after Authentik OIDC browser authorization. The local `bootstrap`
account and its per-VM recovery key remain available for host recovery; they do
not depend on Authentik or NetBird.

`bootstrap_password_hash_file` names a private local SHA-512 hash file for the
permanent recovery account. OpenTofu tracks delivery with one
`terraform_data.recovery_password` resource per started NixOS VM, in lab and
production. Its provisioner uses the PVE guest-agent REST API and temporary
token, with `VM.GuestAgent.Unrestricted` scoped to each pending VM, then
activates the guest's account settings. A changed hash replaces the bootstrap
receipt; it does not replace the VM. The hash is excluded from Nix exports and
Terraform values; state records its local path and fingerprint.

Authentik's LDAP Bind Flow requires TOTP for human binds. SSSD sends the LDAP
password as `password;123456` when it prompts for sudo or authenticates a
directory user. The LDAP reader service account is exempt from MFA so SSSD can
search the directory; the LDAP application grants that account search-only
permission. Offline SSSD credential caching stays disabled. Users must enroll
TOTP in Authentik before using LDAP-backed login or sudo.

Clients use `ldaps://authentik.example.com:636`. Caddy terminates LDAPS on
TCP 636 using the certificate it obtains for the existing HTTPS Authentik
hostname, then proxies plaintext LDAP on the technical VLAN to Authentik's
private, configurable listener. Caddy requires the expected TLS SNI and a
private source address. The router hairpins TCP 636 from internal/VPN networks
to Caddy; port 636 is not in public forwards. Blocky no longer overrides the
old `authentik.internal.example.com` LDAP name.

The LDAP provider, Bind Flow, TOTP stage, service-account MFA exception, SSSD,
Caddy Layer 4 route, and private-only router hairpin are represented in Git.
Keep LDAP bind credentials, bootstrap password hashes, step-ca private keys,
Authentik secrets, and OVH credentials in runtime secret files. You manage
SOPS files and rules; do not edit them as part of this work.

Still to configure before relying on this path: populate the LDAP reader
credentials in Authentik and SSSD runtime files, enroll each human's TOTP,
publish step-ca's generated user CA public key to the VM configurations, and
ensure each human belongs to `linux-users` plus the intended `administrators`
or `tech` group. The Authentik Proxmox OIDC provider is represented in the
blueprint; configure the Proxmox realm and group ACLs on the host before relying
on GUI access. Recovery WireGuard peers are administrator-only.
Talos OIDC grants administrators cluster-admin; Tech has no Kubernetes RBAC
until specific namespaces are selected. The 24-hour Talos admin kubeconfig
certificate lifetime is accepted; renew it through Talos API access as needed.

| Group | Proxmox | VM shell and sudo | Applications and VPN |
| --- | --- | --- | --- |
| Administrators | Full GUI administration through Authentik OIDC; host SSH and GUI through NetBird or recovery WireGuard | Login and sudo on all NixOS VMs; Talos API and Kubernetes API access follow `kubernetes.md` | NetBird administration and all approved resources |
| Tech | Read-only GUI access through Authentik OIDC; no host SSH | Workstation login+sudo; NFS login without sudo; no other VM login | NetBird workstation, private web, Git, DNS, and SSH-CA resources as explicitly assigned; Kubernetes RBAC remains empty until namespaces are chosen |
| Family | No Proxmox access | No VM shell | Authentik SSO and explicitly assigned application resources |
| Friends | No Proxmox access | No VM shell | Authentik SSO and explicitly assigned application resources |

Public Authentik and NetBird listeners remain usable without a NetBird
connection. When connected, authorized peers can use the same public names and
reach other explicitly permitted NetBird resources. DNS reachability does not
grant authorization; NetBird resource policies and application SSO enforce
each group's access.

## Backups and cutover gates

Before stopping services, inventory all required data and backup commands. Once
the repository and private tfvars are ready, take and verify the backups before
running the migration plan. Mailu and Roundcube are the only Kubernetes
application data that must survive; other Kubernetes application volumes can
be removed after the migration is verified. The final backup set must be
retrieved off the Proxmox host and tested for readability/integrity before
wiping it. Include at least:

- Repository/configuration state, exact image versions/digests, runtime secret
  delivery references, and Proxmox VM configuration needed for reconstruction.
- Mailu's application secrets/certificates and every Mailu PVC, especially
  Dovecot mail storage, plus the Mailu and Roundcube PostgreSQL databases.
  They share the in-cluster CNPG `global-pg` cluster; retain its data and WAL
  volumes long enough to recover those databases, or take and verify logical
  database dumps. The old Kubernetes Authentik data is disposable; the target
  VM will be a fresh Authentik instance.
- Garage metadata/config/keys/object data; Harbor PostgreSQL/registry/Redis;
  Forgejo PostgreSQL/repositories/config; runner state only if retained.
- A fresh Longhorn SystemBackup with `volumeBackupPolicy: always`, plus a
  database-consistent recovery copy for Mailu and Roundcube. Wait for the
  SystemBackup to report `Ready` and verify recent backups for every required
  Longhorn volume. The SystemBackup covers Longhorn resources and, according to
  its volume-backup policy, volume data; it does not replace Git manifests,
  Kubernetes secrets, or application-aware database backups.
- Caddy or replacement proxy config, certificates/ACME data, and required
  credentials. Keep secret-bearing backups encrypted and outside Git.
- Encrypted off-host Proxmox state backup and exact QCOW2/image sidecars if
  transferring already-created OpenTofu state. Keep one active state controller.

Do not run the migration plan or wipe the host until the required off-host
backup set is present, readable, and restoration paths are understood. Do not
perform a live migration.
The router and host recovery path must work before relying on workstation,
Authentik, NetBird, Caddy, DNS, or Kubernetes. Every destructive restore/cutover
requires its own explicit approval.

## Work phases

1. **Create the local Proxmox lab:** use [`lab.md`](lab.md) to run the PVE
   9 VM under QEMU/KVM in WSL2 and verify that the local API, storage, guest
   bridge, and OpenTofu workflow work. This lab is separate from the production
   Hetzner Proxmox host.
2. **Finish configuration:** close the inventory and clean up/review the
   repository, private tfvars, VM/subnet/VLAN inputs, and generated configs.
   Do not run the migration plan yet.
3. **Use the local Proxmox lab:** follow [`lab.md`](lab.md) to create a
   separate local `lab` workspace, test one NixOS VM at a time, and verify
   break-glass SSH before testing router, OIDC, or other services. This does
   not validate the production host reinstall, Hetzner public routing, or
   physical-host recovery. Mailu/Roundcube data recovery still requires a
   separate restore test from verified backups.
4. **Back up and retrieve:** stop Mailu writes cleanly, create the fresh
   Longhorn SystemBackup and verified Mailu/Roundcube database recovery copies,
   transfer them off-host, and confirm the restore path. Keep source data until
   restored Mailu and Roundcube are verified.
5. **Review the migration plan:** run the plan only after the backup gate passes
   and review all proposed resource changes before any apply.
6. **Install production Proxmox VE 9:** user performs Hetzner KVM install, bridges, VLANs,
   ZFS/storage, host firewall, and independent recovery WireGuard. Use the
   `install-tofu-access.sh` emitted by `host:render` to install the temporary
   API access broker, its forced-command non-root entry account, a restricted
   bootstrap forwarding account, and the expiry timer. Use the PVE console
   for initial privileged setup where practical. Plan/apply create scoped, expiring
   users/tokens and remove them afterward; no standing API secret is needed. A
   script may install host packages, but should not silently replace network
   configuration.
7. **Bootstrap router and workstation:** build locally, create VM 100 then 200,
   configure static networks/firewall/DNS/VPN, and verify recovery with router
   unavailable. Workstation includes `talosctl` and administration tools.
8. **Create service VMs from workstation:** provision each target individually;
   restore application data before starting services; keep Authentik and its DB
   on VM 301. Validate proxy/identity/VPN dependencies before expanding use.
9. **Build Talos and Flux:** follow [`kubernetes.md`](kubernetes.md). Do not
   start cluster services until node storage, Cilium, CNPG, Longhorn, restore,
   and recovery plans are confirmed.
10. **Close migration:** verify every retained service/data set, retire old
   proxy/Squid dependencies when replaced, and update resource allocations from
   measured use.

## Local Proxmox lab and image workflow

The separate [`lab.md`](lab.md) guide covers the WSL2 QEMU/KVM Proxmox VM,
PVE package repositories, the difference between LXC templates and this repo's
bootable NixOS QCOW2 images, datastore setup, isolated guest networking, local
tfvars, and the first OpenTofu/SSH tests. Follow that guide for the local lab;
this roadmap tracks the production rebuild and migration decisions.

## Private Git and build flow

The workstation and WSL checkout are the bootstrap source. Build and provision
the router and workstation from that local checkout; neither step depends on
Forgejo or CI. After Forgejo is running, push the repository over the private
network. Blocky resolves VM names from the `vms` and `talos.nodes` maps to their
private addresses. It resolves `forge.internal.example.com` to Caddy for the
private-only web UI and TCP 2222 Git route. Do not add either route to public
NAT or ksbh ingress.

The Forgejo runner initiates its connection to Forgejo and polls for jobs; it
does not need an inbound public port. Trusted workflows build application
artifacts and push images to Harbor over the private network. Flux uses a
dedicated deploy key to read the private repository and reconciles with its
Kubernetes service account, so GitOps does not depend on a human Authentik
session. Runner jobs currently have privileged Docker access to their VM; only
trusted repositories and workflows should run there.

## Open decisions

- [ ] Replace the example subnet roles/sizes, VLAN IDs/nicknames, bridges,
  public addresses, and ingress aliases with the user's values in private
  tfvars. The topology and `.254` router/DNS convention are selected; all
  numeric values currently in `infrastructure.tfvars.example` remain samples.
- [ ] Choose two stable Kubernetes Service VIPs from the final services subnet
  (the current examples are `10.54.25.30` for Mailu and `10.54.25.110` for
  ksbh). Reserve them against VM/DHCP use. The current allocator is Cilium LB
  IPAM: `external-lb-ip-range` covers `10.15.25.10`–`10.15.25.250`, and reports
  two used IPs for the two live LoadBalancer Services. Define a target pool
  covering the reserved target VIPs, with a Service selector scoped to the
  intended Services. Replace the supplied BGP advertisement's match-all
  Service selector with an explicit label selector.
  Keep the VIP list in private `bgp.service_prefixes`, router FRR filters and
  firewall rules, public forwards, and DNS aligned. Verify the allocator assigns
  both IPs, the router learns both `/32` routes, and Mailu's needed public mail
  ports/MX records reach its VIP. The active Flux Mailu and ksbh configs still
  pin the old `10.15.25.30` and `.110`; update them and the ksbh chart defaults
  together. Leave disabled Flux directories as historical reference; only
  revisit them if those apps are deliberately reactivated.
- [x] Replace Unbound with Blocky. Static local records, variable DoH
  upstreams with bootstrap resolvers, Prometheus endpoint, query logging, and
  restricted metrics firewall sources are configured.
- [ ] Finalize the VictoriaMetrics scrape source and return route with the
  selected Talos Pod CIDR and BGP design; keep the router metrics ACL source
  list aligned.
- [ ] Inventory published hostnames across `example.com`, `example.net`, and
  `sites.example.org`; Authentik and NetBird point to Caddy, while other web hostnames
  point to ksbh. Public DNS plus router hairpin NAT is selected.
- [ ] Confirm NetBird's deployed version and required public TCP/UDP listeners;
  router NAT will forward its STUN UDP port directly to VM 302.
- [ ] Review existing public mail/game forwards and state which remain.
- [x] Select Authentik LDAP/SSSD for NixOS VM accounts, TOTP for human LDAP
  binds and sudo, Caddy-terminated LDAPS on TCP 636, and local break-glass
  access. The configuration is represented in Git; runtime enrollment remains.
- [x] Define the Tech VM access matrix: workstation login+sudo, NFS login
  without sudo, and no login to other NixOS VMs. Per-VM login and sudo group
  maps are enforced by SSSD and sudo in NixOS.
- [x] Select Kubernetes human access through Authentik OIDC: administrators get
  cluster-admin, Tech gets no RBAC until namespaces are selected, and
  Family/Friends get no cluster access. Talos API credentials remain the
  break-glass path; see `kubernetes.md` for the 24-hour kubeconfig lifetime and
  workstation callback tunnel.
- [ ] After Talos bootstrap, verify OIDC access for administrators, Tech's
  workstation path and namespace denial, and recovery kubeconfig renewal while
  Authentik is unavailable.
- [x] Select two host-owned public IPv4 addresses with host-to-router DNAT,
  router-side ingress aliases, and router DNAT to ksbh, Caddy, and NetBird.
  Route VM traffic through the router and keep Proxmox host egress direct.
- [x] Define Proxmox access: administrators get NetBird SSH and GUI plus
  recovery WireGuard; administrators and Tech get GUI transport; Tech gets no
  SSH. Authentik provides PVE OIDC groups, and Proxmox RBAC grants administrators
  `Administrator` and Tech `PVEAuditor` at `/`.
- [ ] Run `prod proxmox-login`, which sets up the `authentik` OpenID realm in Proxmox.
  Proxmox appends `-authentik` to group names from the OIDC claim. Group autocreation
  stays off: only the administrators and tech groups exist there and give access. Verify
  Tech can view inventory but cannot change guest, storage, node, or cluster settings.
- [ ] Seed SSSD bind credentials, enroll TOTP, and distribute the step-ca user
  CA public key before enabling human LDAP/SSH access.
- [x] Identify Kubernetes data to preserve: Mailu and Roundcube. Other
  Kubernetes application data is disposable; old Kubernetes Authentik is not
  migrated, and the empty NFS/media export has no files to move.
- [ ] Before the migration plan, create a fresh Longhorn SystemBackup with
  `volumeBackupPolicy: always`, and verify Mailu and Roundcube database recovery
  copies plus every required Mailu volume backup off-host.
- [x] Capture the deployed Longhorn manager/data-engine versions: Longhorn
  1.10.1, V1 volumes. Confirm the backup target and restore readiness before
  the migration; use a compatible initial version and upgrade separately.
- [x] Prepare VM 308 for detect-only CrowdSec using its SSH journal, with no
  bouncer or blocking action.
- [x] Export the example tfvars and confirm CrowdSec's LDAP enrollment settings.
- [ ] Replace example tfvars values with the real network and recovery values,
  encrypt the private tfvars, then verify Authentik LDAP login and detections
  after deployment.
- [ ] Decide separately whether to add other log sources, dashboard/metrics
  export, or any enforcement. None are part of the initial CrowdSec setup.
- [ ] Map workloads that still use the empty NFS/media export and decide
  whether to recreate the empty share; confirm runner identity/privilege model.

## References

- [Authentik LDAP provider, bind flows, LDAPS, and code-based MFA](https://docs.goauthentik.io/add-secure-apps/providers/ldap/)
- [Authentik LDAP provider setup](https://docs.goauthentik.io/add-secure-apps/providers/ldap/create-ldap-provider)
- [Caddy automatic HTTPS](https://caddyserver.com/docs/automatic-https)
- [Caddy Layer 4 TLS handler](https://github.com/mholt/caddy-l4/blob/master/docs/handlers/tls.md)
- [Proxmox networking](https://github.com/proxmox/pve-docs/blob/master/pve-network.adoc)
- [Proxmox firewall](https://github.com/proxmox/pve-docs/blob/master/pve-firewall.adoc)
- [Hetzner virtualization networking options](https://docs.hetzner.com/robot/dedicated-server/virtualization/general/)
- [Hetzner host and VM networking for additional IPs](https://docs.hetzner.com/robot/dedicated-server/network/net-config-debian-ubuntu/)
- [Talos on Proxmox](https://docs.siderolabs.com/talos/v1.14/platform-specific-installations/virtualized-platforms/proxmox)
- [Cilium BGP Control Plane Service VIP advertisements](https://docs.cilium.io/en/stable/network/bgp-control-plane/bgp-control-plane-configuration/)
- [NetBird routing peers and Networks](https://docs.netbird.io/manage/networks/how-routing-peers-work)
- [Longhorn 1.10.1 System Backup and volume backup policy](https://longhorn.io/docs/archives/1.10.1/advanced-resources/system-backup-restore/backup-longhorn-system/)
- [Longhorn upgrade path](https://longhorn.io/docs/archives/1.10.1/deploy/upgrade/)
- [Longhorn 1.10.1 system restore limitations](https://longhorn.io/docs/archives/1.10.1/advanced-resources/system-backup-restore/restore-longhorn-system/)
