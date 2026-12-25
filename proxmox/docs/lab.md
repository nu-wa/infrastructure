# Local Proxmox lab

Install a fresh Proxmox VE 9 VM in WSL2/QEMU, then configure it over SSH. Run local commands
from this repository's root in WSL. Blocks marked **PVE** are initial host
administration: use the local PVE console where practical, or the temporary
bootstrap SSH session. Normal plan/apply and guest SSH do not log in as PVE root.
The ISO installer uses the QEMU window; subsequent host setup uses SSH.
The PVE web GUI is optional for viewing guests.
Keep production inputs and secrets out of this lab. Talos stays unselected.

## Stages and status

This is the deployment order the lab reproduces, mirroring the real Hetzner deployment:

1. **Host install**: create the lab PVE host (`infra lab-vm create`), or install PVE manually on Hetzner.
2. **Host bootstrap** (sections 2 to 4): packages, networking, DNS, sysctl, admin keys, sshd, and the WireGuard recovery tunnel. The tunnel needs a sudo restart on the client side.
3. **Firewall and access broker** (section 5): nftables on, broker installed. From here, new connections to the old SSH and API forwards are refused; use the WireGuard path.
4. **Required VMs**: router and workstation, from this checkout through the broker (`lab:select`, `tofu:lab:plan`, `tofu:lab:apply`).
5. **Workstation maintenance**: caddy, authentik and netbird are selected and created the same way, then configured through the workstation, which is the jump host for every guest connection. The deploy step is `lab:deploy`, still in progress.
6. **Later**: move off the recovery tunnel onto NetBird and Authentik.

**Current limit**: builds and `nixos-rebuild` still run from this checkout, with the workstation as the jump host. Running them on the workstation needs its SSH key authorized on each guest in the Nix configuration. That change is still open.

## Known issues and decisions

Each issue below was hit during the lab rebuild. Fixes are in the code unless marked open.

- **QEMU killed by out-of-memory while uploading images.** Six parallel uploads plus the 24 GB VM exceeded WSL's 26 GB. Fix: run OpenTofu with `TF_CLI_ARGS_apply=-parallelism=2`. Open: the VM still grows toward 24 GB, so watch free memory during uploads.
- **Image upload fails with "broken pipe".** Seen once on the workstation image while the tunnel stayed up. Retrying the plan and apply completed it. Open: cause not found.
- **Port 2223 already in use.** passt from the installer, or from an earlier run, kept the forwarded ports. Fix: the code now stops passt before any port check, after the installer, and on stop.
- **Stale OpenTofu lock and orphaned processes.** Killing `infra` leaves its `tofu` child and provider running, and the lock file behind. Recovery: stop those processes by PID, confirm none is running, then move the lock file aside.
- **`wg-quick` needs the config path.** Use `wg-quick up <path to recovery-client.conf>`, not the interface name.
- **Benchmark over the tunnel.** The firewall allows only SSH and the GUI from the tunnel, so `iperf3` is blocked by design. Measured instead with a 200 MB SSH transfer: about 30 MB/s down and 25 MB/s up with QEMU slirp; about 24 MB/s down and 31 MB/s up with passt. The swap made no meaningful difference. The likely limit is the tunnel MTU of 1280 with SSH encryption. Not yet tested: MTU 1420.
- **Bootstrap bundle missing the broker binary.** The installer expects `infra` next to it. Copy the built binary into the bundle directory before running `install-tofu-access.sh`.
- **Broker panicked outside the repo.** `infra` required the repo root on every command. Fixed: the repo lookup is optional, and the render step is skipped when the repo is absent.
- **Lab metadata moved with run artifacts.** `lab select` reads `.cache/lab/<role>.json`. Restore it from the artifacts folder if it's missing. Open: the caddy metadata and image checksum disagreed, so caddy is rebuilt with `lab:image caddy`.

- **Router stalled after its memory was lowered.** Lowering a running router's memory from 2048 to 1024 MiB left its network and guest agent unresponsive. The plan waited on the router refresh for over 10 minutes. Recovery: `qm reset 100` on the PVE host. Lesson: change guest memory with the guest stopped, then start it.
- **Plan stalls on refresh.** Silent plans are now stopped by `.cache/lab/watchdog.sh` after 3 minutes without output, and the apply is rerun. Do not wait on a silent plan.
- **Broker lock left by a killed plan.** The next plan fails with "another broker operation is running". Rerun after the stalled process is gone; the broker clears its own stale lock.
- **Partial image uploads block the next apply.** A killed upload leaves a truncated file on PVE storage, under `/var/lib/vz/import/`. OpenTofu refuses to overwrite it. Check the sizes against the local image and delete the partial file before rerunning.
- **Caddy image metadata and file disagreed.** Rebuilding with `lab:image caddy` fixed it. The build prints "Invalid argument" warnings while reading the Nix store; the build still exits 0.
- **Out of memory closed the whole terminal tab.** QEMU was started from a tmux pane, so it shared that pane's systemd scope. When the kernel killed QEMU, systemd (`OOMPolicy=stop`) stopped the whole scope: shell, agent and tab. Fix: `infra lab-vm` starts QEMU and passt with `systemd-run --user --scope`, and the lab VM is 16 GB instead of 20 GB.
- **RAM-backed `/tmp` fills with upload files.** The Proxmox provider writes multi-GB `multipart*` files to `TMPDIR`, and killed uploads leave them behind. `infra` now sets `TMPDIR` to `.cache/tmp`.
- **Port 2222 may belong to the WSL SSH server.** Use `PROXMOX_LAB_SSH_PORT=2223 PROXMOX_LAB_API_PORT=8007`.
- **Authentik: start the server before the worker** on an empty database; migrating from both at once leaves a partial schema.
- **NetBird ignores `NB_AUTH_SECRET`.** The relay secret and store key must be in `config.yaml`; the module renders it into `/run` at unit start so neither enters the Nix store.
- **`oidc.nix` produced invalid YAML**, so Authentik never created its OIDC applications and NetBird saw a 404 issuer. Each blueprint entry is now indented as a whole block.
- **The LDAP outpost started without its token** and failed `nixos-rebuild switch`. It now waits for `authentik.ldap_outpost_environment_file`.
- **A rebuilt Caddy has a new root CA.** `infra lab-apps trust-ca` updates `lab.yaml` and rebuilds the guests that trust it.

## Workarounds and manual steps (not yet proven from a clean start)

Done by hand during this run; a rebuild from an empty disk must not need them:

- Reset the router (`qm reset 100`) after lowering its memory while it ran.
- Set `started: true` in `lab.yaml` for caddy, authentik and netbird. Without it OpenTofu does not install their sudo password.
- Deleted truncated image uploads in `/var/lib/vz/import/` and leftover `multipart*` files; moved a stale OpenTofu state lock aside.
- Copied the `infra` binary into the PVE host bundle.
- Dropped and recreated the empty Authentik database after a half-finished migration.
- Removed NetBird's start marker before rebuilding it with the new config rendering.
- Added `no-kvmapf` to the running PVE host. The bootstrap code now does it, but no fresh install has run it.
- Stopped silent OpenTofu runs with `.cache/lab/watchdog.sh` (not part of the repo).

Shortcuts in `infra lab-apps` that are lab-only and must change before Hetzner:

- Guest sudo password is read from `~/.config/proxmox-lab/recovery-password`; the SSH config path is `.cache/lab/ssh_config`.
- `verify` gives Authentik's `akadmin` a generated password only if it has none (an existing one is never overwritten), adds it to the administrators group and approves its NetBird user. Before production use it still needs production secret and SSH paths, and it cannot pass a second login factor (MFA).
- `NB_SETUP_PAT_ENABLED=true` stays set on NetBird, and the setup API token (30 days) is kept in the SOPS file and never revoked.
- The Authentik OIDC client secret was seeded from the lab secrets (now generated in `proxmox/lab/secrets/`).
- `trust-ca` edits `lab.yaml` by text replacement.
- NetBird renders its relay secret and store key into `/run/netbird-config/config.yaml` (memory) at start.

## Open problems

- **Group sync from Authentik to NetBird works** (`linux-users`, `authentik Admins` appear as `jwt` groups). The earlier "no name, email or groups" report was a bug in the CLI's login script: it did not decode `&#43;`, so only the `openid` scope was requested. Name and email still show blank for users first created by the broken script; not rechecked with a new user.
- **A role change in Authentik reaches NetBird only at the user's next NetBird sign-in.** Tested: after moving the user from `administrators` to `technical`, SSH was still allowed until they signed in again. Removing them from every group allowed to use the NetBird application refuses SSH at once. Offboarding or demotion should therefore also block or update the user in NetBird.
- A group created in NetBird by hand hides the Authentik group of the same name, so do not create them.
- **`linux-ldap.yaml` had three errors** (fixed): the role permission needs the `authentik_providers_ldap.` prefix; the outpost needs `config: {}`; and the provider's `authorization_flow` is what the outpost runs as its bind flow, so it must be the LDAP bind flow, not the consent flow.
- **SSH and sudo with an Authentik account works on the workstation** (`infra lab-apps directory`, then `sudo-test`): SSH with the admin key, `sudo` with `password;code`; a wrong code is refused. The test account is the `access.username` login, named John Doe. Certificate login through the browser (`step-ca`) is not set up yet.

## NetBird SSH

Works in the lab (`infra lab-apps enroll caddy`, `enroll workstation`, `ssh-test`): from Caddy, `netbird ssh` prints a login link, the user signs in at Authentik with password and one-time code, and gets a shell as their own Linux user. Removing the user from the NetBird group refuses the login. Not tested: `sudo` inside such a session, and a real external device.

- **NetBird's `Default` allow-all policy must be deleted.** With it, any signed-in user can log in as any Linux user on every SSH-enabled machine. `enroll` removes it.
- The daemon must run as root (`hardened = false`), or sessions run as the daemon account and end in `nologin`.
- SSH needs switching on twice: in the client config and per peer on the server.
- In an SSH policy every source group must be a user group listing allowed Linux users.
- The client waits only about 30 seconds for the browser sign-in in our runs.
- NetBird DNS is off on these VMs, so connect by NetBird IP.
- Caddy needed 2 GB to build its own system (it was killed at 1 GB). Building on the workstation would avoid this.

## Recovery routes (tested 2026-12-11)

- Over the WireGuard tunnel with the recovery key and recovery password: Proxmox host, router and workstation directly; Caddy, Authentik and NetBird through the router (`-o ProxyJump=lab-router`). None of these need Authentik or NetBird.
- The generated SSH config reaches service VMs through the **workstation**; use the router jump if the workstation is down.
- With the router down, the Proxmox host has no route to the service VMs. Only the Proxmox GUI console remains (login prompt present; logging in there is untested). No serial console is configured.
- The lab uses one key as both admin and recovery key. Production needs a separate recovery key, kept off the workstation.

## Deploying from the workstation (tested 2026-12-11)

Once the router and workstation exist, run `infra lab-apps handoff` once from the PC. It gives the workstation its own administrator key (also root on Proxmox), copies the repo, OpenTofu state, lab secrets and VM images, installs the pinned tools and builds the CLI in `~bootstrap/dev/infrastructure`. After that, on the workstation:

```sh
export PROXMOX_VE_INSECURE=true   # lab certificate only
mise exec -- tools/infra/target/release/infra plan --lab
mise exec -- tools/infra/target/release/infra apply --lab
```

- The workstation's state is the current one. Every apply stores an encrypted copy on the Proxmox host. Before using the PC again (recovery), run `infra lab-apps fetch-state`, then plan.
- Repo changes are not synced automatically; the workstation has the copy made at handoff.
- **Not yet protected:** the age key and SSH key on the workstation are unencrypted, readable by the `bootstrap` account. Encrypt them before anyone else gets a login there.
- Verified from the workstation: plan, apply and `lab-apps switch caddy`. The other `lab-apps` steps have not been run from it.
- Moving between machines re-runs the recovery password steps, because they are tied to the CLI binary's checksum.

## Application setup

After the guests are applied, run in this order (each is safe to rerun):

```sh
infra lab-apps secrets     # give every VM its own age key
infra lab-apps authentik   # start server then worker
infra lab-apps trust-ca    # current Caddy CA into lab.yaml, rebuild trusting guests
infra lab-apps netbird     # start server and dashboard
infra lab-apps link        # create the NetBird owner, register Authentik as identity provider
```

`caddy` must be switched once (`infra lab-apps switch caddy`) before `trust-ca` if its compose project never started. Then `verify`, `directory`, `sudo-test`, `enroll caddy`, `enroll workstation` and `ssh-test` follow. All of this was run from the workstation on 2026-12-11.

## Outside devices: stand-in public addresses (tested 2026-12-12)

The lab uses the production mechanism for extra public addresses (`host.additional_public_addresses`, `router.public_ingress_addresses`, `router.public_forwards` in `lab.yaml`): `caddy` and `kubernetes` each get an address, and Caddy's ports 80, 443 and NetBird's STUN port 3478/udp are forwarded to it.

| On this PC | Stands in for | Reaches |
|---|---|---|
| `127.0.0.2` | Proxmox's main public address | not used yet |
| `127.0.0.3` | Caddy's extra public address | Caddy 80/443, NetBird STUN 3478/udp |
| `127.0.0.4` | Kubernetes / mail address | reserved, no forwards yet |

How it works: `passt` (the lab server's network layer) listens on those loopback addresses and can only deliver to one guest address, so every forwarded port gets an internal port (port + 20000). A lab-only nftables table on the Proxmox host (`/etc/nftables.d/60-lab-ingress.nft`, written by `lab-vm host-firewall`) sends each internal port to the router's ingress address and the original port, then the router's production rules take over. Production does not use this shim.

Requirements on this PC:
- Ports below 1024 need `sudo sysctl -w net.ipv4.ip_unprivileged_port_start=80` (resets when WSL restarts; `lab-vm start` says so when it is missing). A file capability on `passt` does not work, because passt drops its privileges before opening ports.
- For Windows: WSL mirrored networking exposes a port on any `127.x` address only if the same port is also open on `127.0.0.1`, so `passt` opens every forwarded port there too. This part is in the code but needs a lab restart to take effect on a running lab.
- After `lab-vm host-firewall`, the old forwarded SSH port 2223 is closed (production-style); `lab-vm start` and the readiness wait then use the recovery tunnel.

Tested: from WSL and from Windows, `https://netbird.lab.test` returns 200 and `https://authentik.lab.test` returns 302 through `127.0.0.3` (`curl --resolve`). From Windows only with the temporary `127.0.0.1` listener.

### A real NetBird device on this PC (WSL)

`bash .cache/lab/nb-wsl/run.sh` (asks for your sudo password once) runs `infra lab-apps wsl-test`: it adds a hosts line, starts the NetBird client daemon as root with the lab CA only for that process, signs in as the lab test user through Authentik, shows the connection, and opens an SSH session to the workstation as that user. Tested 2026-12-12: the PC became peer `wsl-pc` in the groups `All`, `administrators`, `linux-users` (synced from Authentik), the connection to the workstation was peer to peer, and `netbird ssh smspl@<workstation>` printed `uid=2011(smspl)`. Remove everything again with `sudo bash .cache/lab/nb-wsl/down.sh` (or leave out `--keep` so the test does it). `netbird ssh` ignores `--daemon-addr`; use `NB_DAEMON_ADDR=unix:///var/run/netbird-lab.sock`.

Not tested: a Windows NetBird client (needs a lab restart for the `127.0.0.1` listeners, hosts-file lines and the lab CA imported on Windows), and `sudo` inside the SSH session.

## Offboarding (tested 2026-12-11)

`infra lab-apps offboard <username>` turns a person off everywhere at once; `--undo` turns them back on.

- **Authentik:** the account is deactivated, its sessions and tokens are deleted. The LDAP directory stops listing it, so the Linux account disappears too.
- **NetBird:** the matching user is blocked and the devices they enrolled are removed. Servers enrolled with a setup key have no owner and stay.
- **Reversible parts:** the account and the block. Removed devices must be enrolled again.
- **Tested** by `lab-apps ssh-test`: blocking in NetBird alone refuses SSH, deactivating in Authentik alone refuses SSH, both together refuse SSH, and after `--undo` plus a new sign-in SSH works again. Each half works on its own, so losing Authentik or NetBird does not leave a way in. Unlike a role change, offboarding takes effect immediately, with no new NetBird sign-in needed.

## Clean rebuild from an empty disk (tested 2026-12-11)

Who does what: the **PC** installs and bootstraps Proxmox, creates the router and workstation, then runs `infra lab-apps handoff`. From then on the **workstation** does everything else (plan, apply, deploys, application setup). In the lab the PC also builds the Caddy, Authentik and NetBird images, because building them inside the workstation (nested virtualization, one vCPU) took over 20 minutes for one image. Production should not need this: images are only used to create a VM once.

| Step | Where | Command |
|---|---|---|
| Install, bootstrap, host network | PC | `lab-vm create`, `lab-vm bootstrap`, `lab-vm host-network` |
| Restart the WireGuard tunnel | PC, needs sudo | the command `host-network` prints |
| Firewall and broker | PC | `lab-vm host-firewall` |
| Router and workstation | PC | `lab image`, `lab select`, `plan --lab`, `apply --lab` for both |
| Move work to the workstation | PC | `lab-apps handoff` (repo, keys, images, tools, `tofu init`) |
| Other VMs | PC builds images, workstation applies | `lab image` and `lab select` on the PC, `handoff` again, then `plan --lab` and `apply --lab` on the workstation |
| Applications | workstation | `lab-apps authentik`, `switch caddy`, `trust-ca`, `netbird`, `link`, `verify`, `directory`, `sudo-test`, `enroll caddy`, `enroll workstation`, `ssh-test` |

Follow a long job with `infra job wait <log>` (prints each step, exits non-zero on an error, a stall or a log that never reaches `exit=0`) and `infra job status <log>` (one line).

### Problems found in this rebuild, and the fix

- **PC disk full froze the lab server.** The lab disk file only grew. Now QEMU gets `discard=unmap`, so deleted data is handed back. Keep 50 GB free before building.
- **`known_hosts` from an old install rejected the new server.** `lab-vm create` now deletes it.
- **Proxmox's first boot can take longer than 10 minutes.** The wait is now 20 minutes and the error says how long it waited.
- **Comparing a running VM's disk with its image always differs** (the guest writes to it). Do not use it as a check; look at the guest instead.
- **Handoff tried to switch VMs that did not exist yet.** It now asks Proxmox (`qm list`) which guests exist.
- **The workstation had no OpenTofu provider.** Handoff now runs `tofu init`.
- **Docker timed out once on a first boot and Caddy's compose unit stayed failed.** The compose unit now `wants` Docker (not `requires`) and restarts on failure.
- **Handoff re-sends all images (about 12 GB, 24 MB/s).** To do: skip images the workstation already has.

Decisions: the workstation is the maintenance point, and it holds the lab age key and the VMs' age keys for deploys (accepted). Guest secrets are SOPS files that each guest decrypts into memory itself; see [Guest secrets](#guest-secrets).

## Guest secrets

Every NixOS guest has one SOPS file (`secrets.<role>.encrypted_file` in `lab.yaml`) and one age key of its own at `/var/lib/sops-nix/key.txt`. `nix/secrets.nix` lists what each role reads. sops-nix decrypts into `/run/secrets` on every boot and switch, and links the paths services already use to it, so a reboot needs nothing from the workstation.

- The lab files are generated in `lab/secrets/vms/` and recreated by every rebuild from empty.
- Authentik's built-in admin `akadmin` gets its password from `bootstrap_env` (`AUTHENTIK_BOOTSTRAP_PASSWORD=...`). Authentik reads it only when it first sets up its database, so changing it later changes nothing, and `/if/flow/initial-setup/` is never left open. Production's Authentik SOPS file needs this key too. Add a one-time code to the account after the first login.
- A value that a service issues at runtime (NetBird setup key, LDAP outpost token) is written to the guest's file and deployed with a switch.
- Harbor's generated configuration holds its passwords, so it is built in memory by Harbor's `prepare` step before every start.
- Not covered: the recovery password hash (needed before a guest has its key), each guest's age key, and keys that applications generate for their own data (Harbor `data/secret`, NetBird and Forgejo state). Talos keeps its secrets in its machine configuration.

Keep `~/.local/share/proxmox-lab/proxmox-ve_9.2-1.iso` and create a new disk
below. These instructions start from empty lab
inputs and new SSH/WireGuard keys.

## 1. Create the disk, install PVE, and connect

**WSL:** Nix, Python 3.11+, mise, OpenSSH, OpenSSL, and WireGuard tools must be
installed. Install the repository tools and check KVM:

```sh
mise install --locked
mise run proxmox:lab:install-qemu
sudo apt-get install wireguard-tools
mise run proxmox:lab:preflight
```

**WSL:** create a new 256 GiB sparse disk. It grows as data is written; this
command must target a new disk, not an existing installation:

```sh
cd ~/.local/share/proxmox-lab
test ! -e pve-lab.qcow2 && qemu-img create -f qcow2 pve-lab.qcow2 256G
```

Boot the existing ISO. Run only one QEMU process for this disk. The 16 GiB
allocation leaves room for PVE and the initial five guests:

```sh
qemu-system-x86_64 \
  -machine q35,accel=kvm -cpu host -smp 4 -m 16G \
  -drive file=pve-lab.qcow2,if=virtio,format=qcow2 \
  -cdrom proxmox-ve_9.2-1.iso -boot order=c,once=d \
  -device virtio-net-pci,netdev=net0,mac=52:54:00:54:00:01 \
  -netdev user,id=net0,hostfwd=tcp:127.0.0.1:8006-:8006,hostfwd=tcp:127.0.0.1:2222-:22,hostfwd=udp:127.0.0.1:51821-:51821 \
  -display gtk
```

In the QEMU window, choose **Install Proxmox VE (Terminal UI)** and accept the
license. Use these installer settings:

| Screen / field | Input |
| --- | --- |
| Target disk | The only disk, `/dev/vda`, 256 GiB |
| Filesystem | `ext4` |
| Disk options → `hdsize` | Full disk, `256` GiB |
| Disk options → `swapsize` | `4` GiB |
| Disk options → `maxroot` | `64` GiB |
| Disk options → `minfree` | `8` GiB |
| Disk options → `maxvz` | Leave at the proposed maximum; do not set to zero |
| Country / timezone | Your country / `Europe/Paris` |
| Keyboard | Your physical keyboard layout |
| Root password | A new lab root password; needed for initial SSH |
| Email | Your notification email |
| Management interface | The single VirtIO NIC |
| Network advanced options → interface name pinning | Enable; name the interface `nic0` |
| Management bond / VLAN | Disabled / no VLAN tag |
| Hostname (FQDN) | `pve-lab.lab.test` |
| IP address (CIDR) | `10.0.2.15/24` |
| Gateway | `10.0.2.2` |
| DNS server | `10.0.2.3` |

The disk split reserves space for PVE and uploaded images on `local`, with
the remaining thin pool used by guest disks on `local-lvm`. The FQDN is a lab
name; you do not need to register a domain. The three `10.0.2.x` addresses
belong to QEMU's outer network; do not enter the later `10.54.x.x` guest or
WireGuard addresses here. [Installer options](https://github.com/proxmox/pve-docs/blob/master/pve-installation.adoc).

Review the summary, install, and allow the reboot. `once=d` boots the ISO
only for the first boot; the reboot starts the installed disk. Wait for the
PVE login prompt. You do not need to open the PVE web GUI.

In another WSL terminal, connect using the root password you just set:

```sh
ssh -p 2222 root@127.0.0.1
```

Because this is a new installation at the same address, remove the old lab
host-key entries once if SSH reports a changed host key:

```sh
ssh-keygen -R '[127.0.0.1]:2222'
ssh-keygen -R 10.54.250.254
```

Check the new fingerprint in the PVE console with
`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`, then reconnect and accept
that fingerprint.

For subsequent starts, use this command in `~/.local/share/proxmox-lab`;
the ISO is no longer required:

```sh
qemu-system-x86_64 \
  -machine q35,accel=kvm -cpu host -smp 4 -m 16G \
  -drive file=pve-lab.qcow2,if=virtio,format=qcow2 \
  -device virtio-net-pci,netdev=net0,mac=52:54:00:54:00:01 \
  -netdev user,id=net0,hostfwd=tcp:127.0.0.1:8006-:8006,hostfwd=tcp:127.0.0.1:2222-:22,hostfwd=udp:127.0.0.1:51821-:51821 \
  -display gtk
```

Keep the same NIC MAC address so the installer's pinned `nic0` name remains
valid. Do not run this second command while the installer QEMU is still running.

**PVE:** configure the no-subscription repository for this disposable lab:

```sh
for source in pve-enterprise.sources ceph.sources; do
  if [ -f "/etc/apt/sources.list.d/$source" ]; then
    mv "/etc/apt/sources.list.d/$source" "/etc/apt/sources.list.d/$source.disabled"
  fi
done
cat > /etc/apt/sources.list.d/proxmox.sources <<'REPO'
Types: deb
URIs: http://download.proxmox.com/debian/pve
Suites: trixie
Components: pve-no-subscription
Signed-By: /usr/share/keyrings/proxmox-archive-keyring.gpg
REPO
```

Keep Debian's base/security sources. Update, then record the node name,
physical NIC, addresses, and storage IDs:

```sh
pveupdate
pveupgrade
```

Reboot PVE after upgrading (`reboot` in its SSH session), wait for its login
prompt in QEMU, and reconnect from WSL with `ssh -p 2222 root@127.0.0.1`.
Then **PVE**:

```sh
hostname -s
ip -br link
ip -br addr
ip route
pvesm status
cat /etc/pve/storage.cfg
test -c /dev/kvm || { echo 'KVM unavailable inside PVE; stop here.'; exit 1; }
```

The example assumes `pve-lab`, pinned NIC `nic0`, uplink `10.0.2.15/24`, gateway
`10.0.2.2`, and storage `local` + `local-lvm`. Use your actual values if they
differ. With the standard fresh storage layout, enable image uploads:

```sh
pvesm set local --content iso,vztmpl,backup,import
pvesm status --content images
```

The second command must list `local-lvm`. `local` holds uploaded QCOW2 files;
`local-lvm` holds the guests' imported boot disks.

## 2. Set lab inputs and keys

**WSL, repository root:** create the private inputs once:

Return to your checkout first (`cd ~/dev/infrastructure`). Do not run mise
tasks from the QEMU disk directory.

```sh
mise run proxmox:lab:prepare
ssh-keygen -t ed25519 -f ~/.ssh/proxmox-lab-workstation -C proxmox-lab
install -d -m 0700 ~/.config/proxmox-lab
umask 077
wg genkey > ~/.config/proxmox-lab/recovery-client.key
wg pubkey < ~/.config/proxmox-lab/recovery-client.key > ~/.config/proxmox-lab/recovery-client.pub
openssl passwd -6 > ~/.config/proxmox-lab/recovery-password.hash
cat ~/.ssh/proxmox-lab-workstation.pub
cat ~/.config/proxmox-lab/recovery-client.pub
nvim proxmox/lab.yaml
```

Edit the existing objects in `lab.yaml` (the single source; `infra config-render` writes the OpenTofu variables):

| Input | Set to |
| --- | --- |
| `proxmox.node_name` | Actual PVE node name |
| `proxmox.endpoint` | `https://10.54.250.254:8006/` |
| `proxmox.image_datastore_id` / `disk_datastore_id` | `local` / `local-lvm` |
| `host.public_nic` | Actual PVE physical NIC |
| `host.public_address` / `public_gateway` | Actual QEMU uplink address / gateway |
| `access.admin_authorized_keys` | Your generated SSH public key |
| Every `access.recovery_authorized_keys` entry | Your generated SSH public key |
| `host.recovery_wireguard.peers[0].public_key` | Your generated WireGuard public key |
| `bootstrap_password_hash_file` | `~/.config/proxmox-lab/recovery-password.hash` (local file, not a guest path) |
| `public_domain` | `lab.test`: application/proxy suffix |
| `internal_domain` | `vm.lab.test`, or your chosen private VM suffix served by Blocky |

Existing inputs using `domain` must replace it with `public_domain` and
`internal_domain`. The former controls application/proxy names; the latter
controls VM names, guest hostname suffixes, and SSH destinations. Blocky
serves the VM records privately; this configuration publishes no external DNS.

Choose the recovery password once at the OpenSSL prompt. Every started NixOS
guest receives this same password automatically after `tofu:lab:apply`.
The hash stays in this private local file and the guests' runtime files;
it is excluded from the Nix export, image, and Terraform inputs/state. The
`lab.yaml` setting contains only its local path. Each guest's destination remains
configurable through `access.bootstrap_password_hash_files`.

Keep the remaining lab defaults: `lab.test`, local TLS enabled, empty public
SSH/GUI source lists, empty public forwards, no additional public addresses,
and LDAP enrollment disabled. Keep `provision.talos: []` in `lab.yaml`. Private keys stay on WSL.

The three bridges have separate jobs:

| Bridge | Job | PVE address |
| --- | --- | --- |
| `vmbr0` | Existing uplink through QEMU to the internet | `10.0.2.15/24` |
| `vmbr1` | Private transit between PVE and router WAN | `10.54.254.1/29` |
| `vmbr2` | Internal VLAN-aware guest switch, no physical NIC | None |
| `vmbr2.1` | PVE management interface on that switch | `10.54.2.1/24` |

PVE NATs router WAN traffic through `vmbr0`. The router connects the guest
VLANs. WireGuard `10.54.250.254` reaches PVE independently of the router.

Render and check the host files:

```sh
mise run lab:check
mise run lab:access
cat .cache/lab/host/etc/network/interfaces
cat .cache/lab/host/etc/nftables.d/50-infrastructure.nft
```

Confirm the rendered uplink NIC, address, and gateway match step 1. Copy the
bundle over the initial SSH connection:

```sh
ssh -p 2222 root@127.0.0.1 'mkdir -p /root/proxmox-host-lab'
scp -P 2222 -r .cache/lab/host/. root@127.0.0.1:/root/proxmox-host-lab/
scp -P 2222 proxmox/host/install-packages.sh root@127.0.0.1:/root/proxmox-host-lab/
```

## 3. Configure host networking and SSH

**PVE, keep this SSH session open through step 5:**

```sh
cd /root/proxmox-host-lab
bash install-packages.sh
cp -a /etc/network/interfaces /root/interfaces.before-lab
install -m 0644 etc/network/interfaces /etc/network/interfaces
ifreload -a
pvesh set /nodes/$(hostname -s)/dns --dns1 10.0.2.3
install -D -m 0644 etc/sysctl.d/90-infrastructure.conf /etc/sysctl.d/90-infrastructure.conf
sysctl --system
bash install-admin-ssh-keys.sh admin-authorized-keys
install -D -m 0644 etc/ssh/sshd_config.d/10-infrastructure.conf /etc/ssh/sshd_config.d/10-infrastructure.conf
sshd -t
systemctl reload ssh
ip -br addr
ip route
```

Expect `vmbr0=10.0.2.15/24`, `vmbr1=10.54.254.1/29`, and
`vmbr2.1=10.54.2.1/24`. The default route must remain via `10.0.2.2`.

**WSL, second terminal:** verify key access before continuing:

```sh
ssh -F /dev/null -p 2222 -i ~/.ssh/proxmox-lab-workstation \
  -o IdentitiesOnly=yes -o PreferredAuthentications=publickey root@127.0.0.1
```

## 4. Establish WireGuard before enabling the firewall

**PVE:** generate the host key locally and start the tunnel:

```sh
cd /root/proxmox-host-lab
umask 077
install -d -m 0700 /etc/wireguard
wg genkey > /etc/wireguard/recovery.key
install -m 0600 etc/wireguard/wg-recovery.conf /etc/wireguard/wg-recovery.conf
systemctl enable --now wg-quick@wg-recovery
wg pubkey < /etc/wireguard/recovery.key
```

Copy the printed **public** key. The host private key stays on PVE.

**WSL:** copy the client configuration and edit its three fields:

```sh
cp .cache/lab/host/recovery-client.conf.example ~/.config/proxmox-lab/recovery-client.conf
chmod 600 ~/.config/proxmox-lab/recovery-client.conf
nvim ~/.config/proxmox-lab/recovery-client.conf
```

- `PrivateKey`: contents of `~/.config/proxmox-lab/recovery-client.key`.
- Peer `PublicKey`: the PVE public key printed above.
- `Endpoint`: `127.0.0.1:51821`.

Start it, then verify a new SSH connection over the tunnel:

```sh
sudo wg-quick up ~/.config/proxmox-lab/recovery-client.conf
ssh -F .cache/lab/ssh_config lab-pve-recovery
```

## 5. Enable the host firewall and install temporary API access

**PVE, through the WireGuard SSH connection:**

```sh
cd /root/proxmox-host-lab
pvesh set /cluster/firewall/options --enable 0
install -D -m 0644 etc/nftables.conf /etc/nftables.conf
install -D -m 0644 etc/nftables.d/50-infrastructure.nft /etc/nftables.d/50-infrastructure.nft
cp -r etc/systemd/system/. /etc/systemd/system/
nft -c -f /etc/nftables.conf
systemctl daemon-reload
systemctl enable --now nftables
bash install-tofu-access.sh
```

The installed broker creates an expiring, privilege-separated API user/token
for each plan or apply, then deletes that user, token, ACLs, and roles when
the command finishes—even if provisioning fails. A one-minute timer removes
expired leftovers if the workstation disconnects. No permanent API token or
exported token secret is needed. Its SSH entry account is `infra-access`,
restricted to fixed broker operations; sudo runs only that root-owned helper.
The installer also creates `infra-jump`, which has no shell/sudo and permits
only forwarding to router/workstation SSH and the PVE GUI. Both usernames are
configurable in `proxmox.access_broker_user` and `proxmox.bootstrap_jump_user`.
Root SSH remains available only for explicit host recovery.

**WSL:** verify a fresh connection after firewall activation, then check access:

```sh
ssh -F .cache/lab/ssh_config lab-pve-access 'infra broker info'
unset PROXMOX_VE_API_TOKEN
export PROXMOX_VE_INSECURE=true
mise run tofu:lab:preflight
```

For an existing attempt that created the old permanent `tofu@pve` identity,
remove it after installing the broker:

```sh
mise run tofu:lab:access:delete
```

This removes only that obsolete automation user and its tokens/ACLs; it does
not alter VMs or Terraform state. The user must carry the old repository's
automation comment, otherwise the command refuses deletion.

Planning uses refresh access, including `VM.Config.Disk` on selected VM IDs:
PVE requires it even to read disk/EFI formats through the provider's storage
endpoint. This bundled privilege is temporary; it is not a read-only grant.
Applying derives exact privileges from the saved
plan, checks them against PVE, and scopes them to individual VM/storage/VLAN
paths without propagation. `Sys.Modify` is leased at `/` only when startup
settings are written. VM allocation is granted only for new VM IDs. A start-only
update receives power-management and VM options permissions (the provider
resends the name), without allocation or upload rights.
Delete/replace plans, disk removal/shrinking, and unaudited changes are blocked.
The default lease lasts one hour; use `--ttl 7200` on a task if a reviewed run
needs two hours (maximum four). See [the permission audit](permissions.md).

The TLS exception above is for this lab's self-signed PVE certificate. Keep
WireGuard up for all plan/apply commands. New connections to the original
TCP forwards are now blocked. To view PVE in a browser, tunnel its GUI:

```sh
ssh -N -F .cache/lab/ssh_config -L 8443:127.0.0.1:8006 lab-pve
```

Open `https://localhost:8443` on the machine running that command.

## 6. Build and create the router, workstation, then Caddy

Run the following sequence **once per role**, in this order:

| Role | Default VM ID | Verify before moving on |
| --- | --- | --- |
| `router` | `100` | WAN route, DNS, outbound HTTPS |
| `workstation` | `200` | SSH, sudo, DNS, outbound HTTPS |
| `caddy` | `300` | `compose-caddy` active and local HTTPS responding |

**WSL:** start with the router:

```sh
mise run lab:image router
mise run lab:select router
```

`lab:select` writes the `provision` section of `proxmox/lab.yaml`; there is no separate provisioning file.

Set `started = true` for the new role. Retain earlier entries and leave
`on_boot` defaults to true. Then create and review the plan:

```sh
mise run tofu:lab:plan
tofu -chdir=proxmox show -no-color lab.tfplan
mise run tofu:lab:apply
```

For the next role, repeat these commands with `workstation`, then `caddy`.
The selection command appends each role; earlier VMs remain selected.

The plan includes `terraform_data.recovery_password["ROLE"]` for each newly
selected, started guest. OpenTofu runs its provisioner after VM creation/start,
using the temporary PVE API token and guest-agent REST API to install and
activate the password. Pending bootstrap grants `VM.GuestAgent.Unrestricted`
only on that VM ID; password delivery uses no SSH connection.
Wait for `ROLE: recovery password installed and activated`. Image builds may
still warn that the guest hash file is absent: it is supplied at runtime.
The recovery account and key do not expire; SSH continues to use your key.

If bootstrap fails, fix guest readiness and run plan/apply again. If you change
the local hash, plan/apply schedules password delivery again. Replacing this
bootstrap resource does not replace the VM or remove its recovery account:

```sh
mise run tofu:lab:plan
mise run tofu:lab:apply
```

**WSL:** verify each guest before building the next:

```sh
ssh -F .cache/lab/ssh_config lab-router
# In the router:
ip route
getent hosts cache.nixos.org
curl -I https://cache.nixos.org
```

```sh
ssh -F .cache/lab/ssh_config lab-workstation
# In the workstation:
sudo -v
getent hosts authentik.lab.test
curl -I https://cache.nixos.org
```

```sh
ssh -F .cache/lab/ssh_config lab-caddy
# In Caddy:
sudo systemctl status compose-caddy --no-pager
```

The bootstrap SSH route is WSL → WireGuard → forwarding-only PVE account →
workstation → service VM. No PVE root login is used.
Router SSH goes directly through PVE. No private SSH key is copied to guests.

Once workstation works, use its DNS resolver for guest SSH names. The router
defines `${VM_NAME}.${internal_domain}` records pointing to VM addresses, separate
from application names that may point to Caddy. For an already-created router,
install those records through a guest update:

```sh
mise run lab:update router
# Run the two deployment commands printed above.
mise run lab:access:workstation
ssh -F .cache/lab/ssh_config-workstation lab-caddy
```

The generated config uses workstation as the jump host for router and service
VMs. Workstation resolves their names through Blocky; WSL does not need to
resolve them. Workstation itself initially retains its IP and restricted PVE jump, because
the recovery WireGuard tunnel only routes to PVE.

When WSL has direct private access to workstation (for example through
NetBird), generate the config with a reachable workstation IP or DNS name:

```sh
LAB_WORKSTATION_HOST=workstation.vm.lab.test mise run lab:access:workstation
ssh -F .cache/lab/ssh_config-workstation lab-caddy
```

Replace the example with the hostname matching your VM name/domain. That first
hostname must resolve on WSL and have a working route; Blocky alone does not
establish connectivity. This mode removes PVE from guest SSH jumps. The
original `.cache/lab/ssh_config` stays available for bootstrap; normal
plan/apply commands do not overwrite `ssh_config-workstation`.
`lab-router-recovery` in either config retains the independent PVE route.

## 7. Trust the lab CA

**WSL:** export Caddy's public root through the guest's bootstrap account and
sudo (enter its recovery password when prompted):

```sh
ssh -t -F .cache/lab/ssh_config lab-caddy \
  'sudo docker-compose -f /var/local/docker/caddy/docker-compose.yml exec -T caddy cat /data/caddy/pki/authorities/local/root.crt' \
  | tr -d '\r' | sed -n '/-----BEGIN CERTIFICATE-----/,/-----END CERTIFICATE-----/p' \
  > proxmox/lab-caddy-root.pem
openssl x509 -in proxmox/lab-caddy-root.pem -noout -subject -fingerprint
```

In `lab.yaml`, update the existing `lab` object:

```hcl
lab = {
  local_tls_enabled = true
  tls_ca_certificate = file("lab-caddy-root.pem")
  tls_ca_trusted_nixos_roles = ["workstation", "authentik", "netbird"]
}
```

Update the existing workstation:

```sh
mise run lab:update workstation
```

Run the two deployment commands it prints. Keep its selected boot image;
configuration updates use `nixos-rebuild`, not disk replacement. Future
Authentik/NetBird images will include the CA.

Check from the workstation:

```sh
curl -I https://authentik.lab.test
```

A `502` is expected until Authentik starts; a certificate error is not.

For browser access from Windows or macOS, run this in WSL:

```sh
ssh -N -F .cache/lab/ssh_config -D 127.0.0.1:1080 lab-workstation
```

Use a browser on Windows with SOCKS5 `localhost:1080`, proxy DNS enabled, and
`lab-caddy-root.pem` imported as a trusted CA. To use a Mac browser, forward
that SOCKS port through an SSH connection to WSL and trust the same root on
the Mac. Callbacks must return to the same lab hostnames. Caddy's private CA
key stays in its VM.

## 8. Add identity services, then applications

Keep LDAP enrollment disabled until Authentik's LDAP outpost works. Build and
provision the next guests using step 6, in this order:

| Role | Prepare before application startup |
| --- | --- |
| `authentik` | Lab-only SOPS file `lab/secrets/vms/authentik.sops.yaml`, generated by `infra lab-rebuild`; see [Guest secrets](#guest-secrets). |
| `netbird` | Its environment comes from its SOPS file; configure its Authentik OIDC provider and policies. |
| `garage` | Lab configuration, credentials, and external Compose volumes/networks |
| `forgejo` | Lab database/credentials and external Compose volumes/networks |
| `harbor` | Lab credentials and external Compose volumes/networks |
| `runner` | Working Forgejo and lab runner registration |
| `nfs`, `crowdsec` | Empty lab export directory; CrowdSec in observation mode |

You manage SOPS encryption and private secret delivery. Put runtime files in
the paths configured in `lab.yaml`, with root-only permissions. The images
alone do not supply these credentials or complete application enrollment.

Once a fresh lab service has its runtime files and storage ready, create its
configured startup marker **inside that VM**, then start its units:

| Role | Marker | Units |
| --- | --- | --- |
| Authentik | `authentik.restore_approval_file` | `podman-authentik-server`, `podman-authentik-worker` |
| NetBird | `netbird.activation_file` | `podman-netbird-server`, `podman-netbird-dashboard` |
| Other Compose roles | `/var/lib/infrastructure/ROLE-start-approved` | `compose-ROLE` |

Use `sudo install -D -m 0600 /dev/null MARKER_PATH`, then
`sudo systemctl start UNIT...`, replacing the placeholders from the table.
Start Authentik's LDAP outpost only after supplying
`authentik.ldap_outpost_environment_file`. Enable NetBird's router enrollment
only after its access policies exist. Detailed identity/access requirements
are in [`roadmap.md`](roadmap.md#authentication-and-account-design-selected).

Verify Authentik HTTPS and login, then NetBird enrollment and allowed/denied
access. Keep host WireGuard working throughout. Test workstation-to-PVE
management access with the router stopped before relying on that path.

This lab does not test production public routing, Talos, or Mailu/Roundcube
restoration.

## NetBird to the service VMs from the PC (tested 2026-12-12)

- Forgejo, Garage and Harbor are reachable over NetBird SSH from the PC, including `sudo` with the Authentik password and one-time code (`lab-apps wsl-test --target <role>`; a wrong code is refused).
- The services network may only send TCP 80/443 and NTP to the internet, so those VMs never connect directly: their traffic goes through the NetBird relay. The relay works only if the PC client runs with `NB_DISABLE_EBPF_WG_PROXY=true` (WSL2's kernel loses relayed packets with the eBPF proxy). `wsl-setup` now writes that into the start script.
- NetBird's address range comes from `netbird.overlay_cidr`: `lab-apps link` sets it on the NetBird account, and the guests' firewalls allow the same range. Change it in `lab.yaml` only.
- `lab-apps handoff` now regenerates the rendered configuration on the workstation. Before, the workstation kept deploying stale values (git-ignored file, not copied).
- New steps: `lab-apps login <role>` (directory login on a guest), `lab-apps ssh-policy <role>`, `lab-apps sudo-test [role]`.
- The lab pins Garage to `dxflrs/garage:v2.6.0` (production still needs its own pinned version).

## One command for the whole lab: `infra lab-rebuild` (tested 2026-12-12)

`infra lab-rebuild` wipes the lab and runs every step in order: Proxmox install and bootstrap, host network and firewall, router and workstation, handoff, the six other images, the service VMs from the workstation, recovery access for every guest, Authentik, Caddy, NetBird, directory login, `sudo`, enrollment, the SSH and offboarding test, and the real-device test from this PC to the workstation, Forgejo, Garage and Harbor.

```sh
LAB_SUDO_PASSWORD=... infra lab-rebuild > .cache/lab/rebuild.log 2>&1 &   # password only for this process
infra job wait .cache/lab/rebuild.log --stall 1800                          # fails on an error or a stall
infra lab-rebuild --list                                                    # step names
infra lab-rebuild --from <step>                                             # continue after a failure
```

The password is needed only for three steps on this PC (low-port setting, WireGuard tunnel, the PC's NetBird client). Nothing is written to disk. Without it the steps use `sudo -n`.

### Problems found in this run, and the fix

- **First boot of a new guest sometimes hangs** (router: kernel fault while unpacking the initramfs; workstation: stuck in the firmware). Nested virtualization on WSL2. `qm reset` fixes it. An apply step that fails now resets guests whose agent does not answer, plans again, and retries once. A guest also rebooted by itself once (Authentik); the cause is unknown.
- **A saved plan goes stale after a failed apply.** The retry plans again.
- **Handoff skipped images by file size.** A rebuilt image often has the same size, so the workstation kept a stale one and the plan's checksum check failed. Handoff now compares SHA-256.
- **A Nix build on the workstation died with a segmentation fault once.** Re-running the step worked. No memory pressure was found.
- **`mise install` on the workstation failed once on a GitHub API call.** Transient; re-run.
- **Authentik's first start runs database migrations and takes several minutes** in the lab.
- **Files the workstation changes were not on the PC.** `trust-ca` (the Caddy CA in `lab.yaml`) and `link`/`enroll` (the NetBird token in `lab/secrets/netbird.sops.yaml`) run on the workstation, but the real-device test runs on the PC. New steps `pull-ca` and `pull-netbird-secrets` copy them back.
- **The first SSH to a freshly enrolled guest from the PC is refused until the connection exists.** The PC test now retries.
- The workstation disk is 64 GB (32 GB filled up while copying images).

## Single uninterrupted `infra lab-rebuild` (tested 2026-12-12)

58 steps, one run, no resume and no automatic retry needed: **about 80 minutes**, every test passed.

How the lab flow changed to get there (lab only; production still deploys from the workstation):

- The PC builds all 8 images first, then creates all 8 guests in one `apply`. No handoff, no copying images to the workstation.
- Every app step (Authentik, NetBird, link, enroll, login, sudo, offboarding, real-device tests) runs from the PC over SSH.
- The workstation is back to 2 CPUs / 2 GB. The lab Proxmox VM has 8 CPUs / 20 GB. `tofu apply` runs with parallelism 4.
- Handoff image copy is compressed with zstd (the PC to workstation link runs at about 25 MB/s whatever the cipher, so this was 3.4x faster). The "already there?" check had a 3 minute limit that hashing 20 GB could not meet, so it re-sent everything. Now 15 minutes.
- Handoff and `host-network` retry once after a dropped connection (rustup download failure, sshd restart).
- Authentik: start without waiting (`restart --no-block`), then wait up to about 15 minutes for readiness, because the first start pulls its image and migrates the database.

Still slow: `switch` and `trust-ca` build NixOS configs on the 2 CPU workstation. Next step: build them on the PC and copy the closure.

### Why the image upload was slow, and the fix (2026-12-12)

Measured from the PC with plain `ssh ... cat > /dev/null`:

| Path | Speed |
|---|---|
| PC to Proxmox through the WireGuard recovery tunnel | about 30 MB/s (4 parallel streams: still 31 MB/s; larger tunnel MTU: slower, 8 MB/s) |
| PC to Proxmox over passt TCP directly (before the host firewall closes it) | about 93 MB/s |
| Cipher choice (aes-gcm, chacha) | no change |

The limit is WireGuard over passt's UDP forwarding, not SSH or the disks. Fix, lab only: `infra lab-vm preload-images` runs before the firewall step and streams each image, zstd-compressed (3.4x smaller), straight into `/var/lib/vz/import/nixos-<role>-<sha256>.qcow2` on Proxmox. The module uploads with `overwrite = false`, so `tofu apply` should find the files and skip the 20 GB upload (to be confirmed in the next full run).

Builds after boot (`switch`, `trust-ca`) now run on the PC (`INFRA_BUILD_LOCAL=1`, set by `lab-rebuild`) and copy the closure to the guest. Tested: `switch caddy` took 19 s.

### Talos ISO pinned (2026-12-12)

Schematic `53513e54...` (Talos Image Factory: `siderolabs/qemu-guest-agent`, `iscsi-tools`, `util-linux-tools`, the last two for Longhorn), Talos v1.14.0, `metal-amd64.iso` SHA-256 `09d140ae...`. The schematic file is `.cache/talos/schematic.yaml`. The values are pinned in `lab.yaml`, `infrastructure.tfvars` and the examples. Still missing for a lab Talos node: a virtual data disk instead of the passed-through NVMe, `started: true` for one node, and a CLI step that runs `talosctl` (config, apply, bootstrap, kubeconfig).

### Lab Talos node (tested 2026-12-12): `infra lab-apps talos`

One virtual node, `talos-01` (VM 400, 4 vCPU, 4 GiB, 40 GiB), static `10.54.20.10`, router DNS, no DHCP, no cloud-init (the plan audit in `plan.rs` refuses cloud-init VMs on purpose). Result: `talos-01 Ready control-plane v1.35.0`.

How it works:
- The lab ISO comes from its own Image Factory schematic (`.cache/talos/schematic-lab.yaml`): the same extensions plus the kernel argument `ip=10.54.20.10::10.54.20.254:255.255.255.0:talos-01:eth0:off:10.54.20.254`, so the node has its address and router DNS before any config exists. Pinned in `lab.yaml` only (`metal-lab-amd64.iso`, SHA-256 `3d8349c0...`); production keeps the plain schematic and sets the address at the console.
- `lab-apps talos` forwards the Talos API (50000) and the Kubernetes API (6443) through the router over SSH, generates the config with `talosctl`, applies it, bootstraps and writes `.cache/lab/talos-cluster/kubeconfig`.
- Talos 1.14 uses config documents. The patch uses `UnattendedInstallConfig`, `HostnameConfig`, `ResolverConfig`, `TimeSyncConfig`, `KubeNetworkConfig` and `KubeAuthenticationConfig` (Authentik as OIDC issuer with the lab CA inline); only the interface (selected by MAC) and VIP stay in the v1alpha1 part.

Problems found:
- The router's DHCP is off by design: a temporary dnsmasq stand-in was rejected and removed.
- Cloud-init is refused by the plan audit.
- Talos defaults to NTS time (TCP 4460), which the router blocks; the node then waits for time sync. Plain NTP (`pool.ntp.org`, UDP 123) works.
- The NIC is `ens18`, not `eth0`: select it by MAC.
- The boot order must be disk first, then ISO (`scsi0`, `ide2`), or the node reinstalls from the ISO after every reboot.
- `lab.provision.talos` selects the node; the old "no Talos in the lab" guard in `lease.rs` is gone (the production-endpoint guard stays).
- The provider refuses an ISO that is already in the datastore ("already exists"); a leftover from an earlier attempt must be deleted. The same can hit images preloaded by `preload-images`: to check in the next full run.
