# Proxmox deployment permission audit

Scope: bpg/proxmox **v0.112.0**, the VM/file resources in both root modules,
PVE **9.2.26** running in the lab, and their create/read/update paths. The
NetBird Terraform root talks to NetBird, not PVE. PVE host networking, storage
configuration and initial access setup require local host administration.
Normal plan/apply connects as the restricted broker account, not root. Password
delivery uses the guest-agent REST API with the temporary API token and an
explicit per-VM exec grant. It does not use PVE root SSH or guest SSH.

The provider's sample role is explicitly described as likely too permissive.
It is not a minimum privilege specification. The linked PVE HTML page returned
HTTP 403 during this audit; its official `pveum.adoc` source and the installed
PVE permission code were inspected instead.

## Operation-to-privilege mapping

All ACLs below are exact-path grants with **propagate=0**, to both the temporary
user and its privilege-separated token. There is no blanket role on `/`.

| Operation actually used | API / field | Privilege and scope |
| --- | --- | --- |
| Node/task reads | Node status, worker/task polling | `Sys.Audit` on `/nodes/NODE` |
| VM refresh | VM config/status; configured QEMU agent network info | `VM.Audit`, `VM.GuestAgent.Audit` on `/vms/VMID` |
| Disk/EFI format refresh | `GET /nodes/NODE/storage/STORE/content/VOLUME` when VM config omits the format | `Datastore.Audit` on storage **and `VM.Config.Disk` on the owning VM**, even during planning |
| Uploaded-file refresh | `GET /nodes/NODE/storage/STORE/content` | `Datastore.Audit` on `/storage/STORE` |
| Import/ISO upload | HTTP storage upload | `Datastore.AllocateTemplate` on that upload storage, only when a file is created |
| Read import/ISO as disk source | `import-from`, CD-ROM volume access | `Datastore.Audit` on source storage; `AllocateSpace` is not necessary merely to read that source |
| Allocate boot/EFI/data disks | New disk size / `efidisk0` | `Datastore.AllocateSpace` on target storage; `VM.Config.Disk` on the VM |
| Create VM | `POST /nodes/NODE/qemu` | `VM.Allocate` on the new `/vms/VMID` only |
| CPU / memory | `cpu`, `cores`, etc. / `memory`, `balloon`, etc. | `VM.Config.CPU` / `VM.Config.Memory` on VM |
| Virtual hardware | `acpi`, `machine`, `scsihw`, `vga`, serial socket | `VM.Config.HWType` on VM |
| General options | `agent`, `bios`, `description`, `name`, `onboot`, `ostype`, `protection`, `tags` | `VM.Config.Options` on VM |
| Startup ordering | `startup` | `VM.Config.Options` on VM **and `Sys.Modify` on `/`** |
| Disk/boot config | `boot`, disk settings | `VM.Config.Disk` on VM |
| NIC config | `netN` | `VM.Config.Network` on VM plus `SDN.Use` on `/sdn/zones/localnetwork/BRIDGE[/VLAN]` |
| Talos ISO attachment | `ide2` CD-ROM | `VM.Config.CDROM` on that Talos VM; no CD-ROM grant for ordinary NixOS VM creation |
| Start/stop/reboot | Power endpoints, provider reboot-after-update | `VM.PowerMgmt` on affected VM |
| Pending recovery-password bootstrap | `POST /nodes/NODE/qemu/VMID/agent/exec`, `GET .../agent/exec-status` | `VM.GuestAgent.Unrestricted` only on that `/vms/VMID` during apply |

`infra permission-plan` derives write requirements from saved-plan resource
changes. Existing uploaded-file no-ops do not receive upload privileges.
Existing VM no-ops get only refresh rights. Existing-VM updates do not receive
`VM.Allocate`. Every update needs `VM.Config.Options`: v0.112.0's `vmUpdate`
always resends the VM name, even for a start-only update. Start-only adds
`VM.PowerMgmt` as well. Updates that keep `started=true` need power access
because `vmFinalizePowerState` can restart a VM that stopped since refresh;
reboot-required configuration changes can also stop/restart it.
Changes outside the audited field/resource mapping stop before write credentials
are requested. Plan delete/replacement, disk removal/shrinking/relocation and
removing VM protection are blocked; existing `prevent_destroy` protections stay.

Refresh rights are not strictly read-only: the provider reads boot/data and EFI
disk formats through the storage volume-info endpoint. Its
`PVE::Storage::check_volume_access` check requires `VM.Config.Disk`, in addition
to `Datastore.Audit`. The refresh profile therefore includes this bundled
privilege on each selected VM ID. It remains temporary and non-propagating;
planning receives no VM allocation, upload, power, or root `Sys.Modify` rights.

## What is deliberately not granted

- `Permissions.Modify`, `User.Modify`, `Realm.AllocateUser`, `Realm.Allocate`,
  `Group.Allocate`: API identities do not manage IAM or their own leases.
- `Datastore.Allocate`: no storage creation, storage configuration, or broad
  datastore/volume deletion is needed.
- `Sys.PowerMgmt`, `Sys.Console`, `Sys.Syslog`, `Sys.Incoming`,
  `Sys.AccessNetwork`: no PVE shutdown/console/log management, incoming migration,
  or PVE-side download-from-URL is used. Local images upload over HTTP.
- `Pool.*`, `Mapping.*`, `SDN.Allocate`, `SDN.Audit`, `VM.Clone`, `VM.Backup`,
  `VM.Migrate`, `VM.Replicate`, `VM.Snapshot*`, `VM.Console`,
  `VM.Config.Cloudinit`: those features are not configured in these modules.
- `VM.GuestAgent.FileRead`, `.FileWrite`, `.FileSystemMgmt`: password delivery
  submits the atomic install/activation command through `agent/exec` and polls
  `agent/exec-status`. Both endpoints explicitly require
  `VM.GuestAgent.Unrestricted`; it is added only for bootstrap resources with
  a create action (including a replacement/retry), not ordinary refresh or
  unchanged bootstrap resources. Provider IP discovery uses `.Audit`.

PVE privileges bundle actions: `VM.Allocate` permits both creation and removal;
`VM.Config.Disk` permits adding, modifying, and removing disks. There is no
create-only or resize-only variant to claim. They are leased only when needed,
on the individual VM ID, with protected resources and destructive-plan guards.
`Sys.Modify` also affects sensitive host settings, so it is never left assigned
between operations. API permission checks cannot narrow its meaning to startup
order; the short lease limits its exposure.

## Source trace for the configured deployment

The follow-up review traced `main.tf`, both VM modules, their variables and
outputs, `configuration.tf`, the pinned provider configuration, and the Nix
flake/import graph for all eleven guest roles. The separate NetBird Terraform
root configures NetBird policy and OIDC; it does not use the PVE provider.

| Phase | Pinned provider source and call | PVE check traced |
| --- | --- | --- |
| Existing VM discovery | `vmRead` → `Cluster.GetVMNodeName` → cluster resources | VM visibility through `VM.Audit` |
| Existing VM config/status | `vmRead` → `GetVM`, `GetVMStatus` | `VM.Audit` on the VM |
| Boot/data disk format | `disk.Read` → `GetDatastoreFile` if format is absent | Storage `Content.info` → `check_volume_access`: storage audit and owning VM disk privilege |
| EFI disk format | `vmReadCustom` → the same `GetDatastoreFile` fallback | Same storage/VM checks as boot/data disks |
| Pool discovery | `vmReadCustom` → `findPoolForVM` | Pool listing is filtered; these modules assign no pool and grant no pool visibility |
| Agent readiness/IPs | `network.ReadNetworkValues`, agent ping/network interfaces | `VM.GuestAgent.Audit`; no agent exec or file write |
| File refresh and upload | `fileRead`, `fileCreate`: content listing, HTTP upload, listing again | Storage audit for listing; template allocation for ISO/import upload |
| VM creation | `vmCreateCustom`: config, imported/blank disk, EFI, NICs | VM allocation; per-field config checks; source storage audit; target space allocation; exact bridge/VLAN use |
| Imported boot disk resize | `ResizeVMDisk` after creation | `VM.Config.Disk` and target `Datastore.AllocateSpace` |
| Existing VM update | `vmUpdate`: changed fields plus unconditional name submission | Corresponding config groups plus `VM.Config.Options` even for start-only updates |
| Existing disk flag update | `disk.Update` preserves the volume and removes import/format/size from the update | VM disk config; no new storage allocation grant |
| Existing disk growth | `vmUpdateDiskSize` → resize endpoint | VM disk config and target space allocation; the latter is checked inside the resize handler |
| Startup order | Create/update includes `startup` | VM options plus root `Sys.Modify` |
| Start/stop/reboot | `vmCreateStart`, `vmFinalizePowerState`, `vmRestartRunning` | VM power management; guest-agent readiness uses audit |
| Async task status/log | Task API polling | Node-scoped audit included in the lease |
| Recovery-password bootstrap | Local provisioner: config/name check, agent ping, exec with stdin, exec-status polling | VM audit; agent audit; agent unrestricted for exec/status |

The Nix image module enables the QEMU guest agent on every NixOS role. Guest
network links match the Terraform NIC MAC addresses; workstation uses the
management network and service VMs use the technical network. Recovery login
and sudo are guest settings. Password delivery is tracked by OpenTofu's
`terraform_data.recovery_password` resources, whose local-exec provisioner uses
the PVE guest-agent REST API with the inherited temporary API token. The hash
is sent in `input-data`; PVE performs the QGA base64 encoding itself. No hash
is included in command arguments or logged API errors. The provisioner checks
the node/VM/name, waits for agent ping, submits exec once, and polls its PID.
It requires `VM.GuestAgent.Unrestricted` on each pending VM. Replacing or
removing this bookkeeping resource does not delete a VM, disk, password file,
or recovery account; only this exact resource family is exempt from the
destructive PVE plan guard. State contains a source path/fingerprint, not the
password hash. A failed provisioner fails apply and is retried; unchanged
successful bootstrap resources do not run again. Guest-side password drift is
not read back by this resource. `lab:update` uses guest SSH and `nixos-rebuild`; it does not replace the
boot disk or need additional PVE token privileges.

Nix service activation is distinct from VM creation: lab Caddy may start
automatically with local TLS, while other Compose applications, Authentik,
NetBird enrollment, and the SSH CA have runtime files/approval gates. Those
gates do not require PVE IAM or unrestricted guest-agent API permissions.
Talos adds ISO/CD-ROM and serial-socket configuration; physical disk attachment
remains a separate root operation. There is no clone, cloud-init, PCI/USB
mapping, HA, backup, snapshot, migration, or host-network resource in the root
deployment that would require the corresponding extra API privileges.

This trace found no additional missing privilege for the currently declared
module operations after correcting disk-format refresh. It is a source review,
not an executed workstation plan, VM apply, or service acceptance check.

## Credential lifecycle

1. The client connects as `proxmox.access_broker_user` (default `infra-access`),
   with a server-enforced forced command and forwarding disabled. Its sudoers
   entry permits only the five exact broker actions, using isolated Python
   and root-owned code/manifest. The local privileged helper creates a unique
   `tofu-LEASE@pve` user with no password,
   an expiring `run` token, and per-path roles. The default lifetime is one hour;
   the caller may request 5 minutes to 4 hours. Both user and token expire.
2. The workstation holds the secret in memory and passes it to OpenTofu only
   through the subprocess environment. It is not printed, written to tfvars,
   or intentionally added to state. Existing broader environment credentials
   and root-ticket overrides are removed from that subprocess environment.
3. Real `/access/permissions?path=...` calls verify the user/token intersection
   at each exact path, including non-propagating grants. Storage status/content
   and upload listing are checked separately. Apply scopes are checked before
   OpenTofu applies anything.
4. Success, command failure, and normal interruption all trigger revocation:
   disable user, remove user/token ACLs, remove token, remove user, remove roles
   and the local cleanup receipt. A failed cleanup keeps the user disabled and
   retains the receipt for retry.
5. A host timer checks expired receipts every minute. PVE expiration rejects
   abandoned credentials even before the timer deletes their metadata.
6. Maintenance runs repeat this lifecycle with the new plan's requirements.
   No API identity needs to stay enabled while idle. `tofu:lab:access:delete`
   removes the old permanent repository-managed `tofu@pve` account and its
   tokens/ACLs; it does not delete VMs or Terraform state.

The privileged local broker does not call VM mutation APIs or alter guest disks.
No root SSH login is used to invoke it. The separate `bootstrap_jump_user`
(default `infra-jump`) has no sudo or session access and permits local TCP
forwarding only to the configured router/workstation SSH ports and loopback
PVE GUI. Steady guest connections use workstation and Blocky names. The
generated `lab-pve-recovery` alias is the explicit emergency root route.
Permanent
human recovery SSH accounts/keys are separate and are not expired or deleted.
Do not grant the API token IAM permission simply to let it delete itself.

These non-root entry accounts require the updated rendered host installer.
They have not been installed or exercised on the live host in this change.
SSH restrictions follow the OpenSSH [ForceCommand/forwarding documentation](https://man.openbsd.org/sshd_config)
and [authorized-key restrictions](https://man.openbsd.org/sshd.8).

## Sources inspected

- [Provider overview, sample-role warnings, SSH and root-only operations](https://bpg.sh/docs/).
- [File resource](https://bpg.sh/docs/resources/virtual_environment_file/),
  [VM resource](https://bpg.sh/docs/resources/virtual_environment_vm/), and
  [VM lifecycle guide](https://bpg.sh/docs/guides/vm-lifecycle/).
- [Pinned v0.112.0 provider source](https://github.com/bpg/terraform-provider-proxmox/tree/v0.112.0):
  `proxmoxtf/resource/file.go`, `proxmoxtf/resource/vm/vm.go`, disk/network
  implementations, API clients and request bodies. Provider-side defaults and
  refresh calls were checked in addition to the HCL fields.
- [Official pveum source: privileges, warnings, tokens, paths](https://github.com/proxmox/pve-docs/blob/master/pveum.adoc).
- The lab's installed `/usr/share/perl5/PVE/API2/Qemu.pm` and `PVE/Storage.pm`:
  option-specific checks and `check_volume_access`. Compared with
  [upstream VM API](https://github.com/proxmox/qemu-server/blob/master/src/PVE/API2/Qemu.pm).
- [Guest-agent command privileges](https://github.com/proxmox/qemu-server/blob/master/src/PVE/API2/Qemu/Agent.pm),
  [storage volume-info endpoint](https://github.com/proxmox/pve-storage/blob/master/src/PVE/API2/Storage/Content.pm),
  [bridge/VLAN ACL paths](https://github.com/proxmox/pve-guest-common/blob/master/src/PVE/GuestHelpers.pm),
  [storage API](https://github.com/proxmox/pve-storage/blob/master/src/PVE/API2/Storage/Status.pm),
  [effective permissions](https://github.com/proxmox/pve-access-control/blob/master/src/PVE/API2/AccessControl.pm),
  and [user/token removal](https://github.com/proxmox/pve-access-control/blob/master/src/PVE/API2/User.pm).

## Verification and limits

Password delivery now uses the guest-agent REST API instead of SSH. The
`agent/exec` and `agent/exec-status` handlers both explicitly check
`VM.GuestAgent.Unrestricted` on `/vms/{vmid}`. The apply permission mapping
adds it only for pending recovery bootstrap creation/replacement, and the
normal lease cleanup removes it afterward. The transport checks guest
identity, waits for readiness, submits execution once, and polls its PID.
This API transport change has not been executed or tested, at the user's
request. Earlier SSH delivery verification does not validate this transport.

Correction after the router was created: the original live plan exercised an
uploaded image and a new VM, not refresh of an existing VM's disks. The next
workstation plan exposed the missing disk-format refresh privilege above.
The refresh profile and documentation were corrected; the correction has not
been tested or run against PVE, at the user's request.

Local tests cover each missing privilege, exact scopes, read-only planning,
start-only maintenance, destructive/unknown-plan rejection, credential expiry,
partial-grant rollback, failed-cleanup disable/retry, and complete identity/role
removal. The rendered host bundle builds and its installed-script syntax is
checked.

Live checks on the lab's PVE 9.2.26 passed: a temporary read-only identity ran
the actual provider refresh/plan (existing uploaded image: no-op; router VM:
create). The resulting apply contract passed effective-permission and storage
checks at 11 exact ACL paths. Both leases removed their user, token, ACLs and
roles; subsequent requests with each revoked token returned HTTP 401. No VM
apply was executed. These checks do not establish guest boot or application
behavior, or exercise every future update against the host.

The final installed-broker workflow also passed `mise run tofu:lab:plan`:
1 VM to add, 0 changes, 0 deletions; existing image retained. Cleanup left no
automation users or pending receipts, and the expiry timer was active. The
old repository-owned permanent `tofu@pve` identity was removed. All 26 local
regression tests passed, along with the lab Nix evaluation and rendered-script
checks. Production installation and VM apply remain untested.
