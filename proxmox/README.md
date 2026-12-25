# Proxmox

OpenTofu creates the VMs, NixOS configures them, and `tools/infra` drives both.

## Layout

| Path | Contents |
| --- | --- |
| `*.tf`, `modules/` | OpenTofu: VM declarations and inputs (`variables.tf`) |
| `flake.nix` | NixOS systems, disk images and Compose bundles |
| `nix/` | Shared NixOS modules (access, disk image, secrets, service VM, NetBird peer) and `task.sh`, used by the `mise` tasks |
| `vms/<name>/` | One VM: `configuration.nix`, plus `compose.nix` for container services |
| `host/` | Setup of the Proxmox host itself, including `permissions.json`; `collect-inventory.sh` records the old server |
| `lab/apps/` | Lab-only application start scripts, the Longhorn test, and `db-restore-test.sh` for old database dumps |
| `lab/secrets/` | Lab-only encrypted secrets, recreated by the lab rebuild |
| `docs/` | Documentation |

## Inputs

| File | Used for |
| --- | --- |
| `infrastructure.tfvars` | Production (not in Git); start from `infrastructure.tfvars.example` |
| `infrastructure.tfvars.sops.json` | Encrypted copy of it. After a change: `sops --encrypt --input-type binary --output-type json --filename-override proxmox/infrastructure.tfvars.sops.json proxmox/infrastructure.tfvars > proxmox/infrastructure.tfvars.sops.json` |
| `lab.yaml` | Lab; start from `lab.yaml.example` |
| `lab.tfvars.example` | Test input for the CLI |
| `lab-provisioning.tfvars.example` | Which VMs to create, with their images |

`generated/` and `lab.generated.tfvars.json` are written by the CLI. Do not edit them.

## Documentation

- [Operations: disks, backups, reinstall](docs/operations.md)
- [Lab](docs/lab.md)
- [Kubernetes](docs/kubernetes.md)
- [Permissions](docs/permissions.md)
- [Roadmap and design decisions](docs/roadmap.md)
