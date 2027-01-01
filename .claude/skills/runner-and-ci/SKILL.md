---
name: runner-and-ci
description: How the Forgejo Actions runner VM and the CI workflows in this repo work (labels, capacity, cache, registry login, automatic cleanup), and how to write or change a workflow. Use for CI failures, disk-full runner, cleanup, runner config changes, or adding a workflow.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Runner and CI

## Pieces

- Forgejo (git, Actions) runs on the `forgejo` VM; the **runner** is its own VM (`proxmox/vms/runner/`, role `runner`)
  running the Forgejo runner container via Docker Compose (`vms/runner/compose.nix`). Settings: the `runner`
  object in the tfvars (image, directories, env file). Its identity (`.runner` file) and Docker registry login
  are in `proxmox/secrets/vms/runner.sops.yaml` (keys `runner_file`, `docker_config`), copied by the unit's
  `preStart` in `vms/runner/configuration.nix`.
- `compose.nix` config: capacity 4, job timeout 3h, labels `docker` and `kind` (image
  `ghcr.io/catthehacker/ubuntu:act-latest`) and `cocaine` (no image: the job must set `container:`), privileged
  job containers with the Docker socket, `force_pull`. Jobs are already logged in to Harbor (so they can push to
  `harbor.<internal domain>/registry/...`).
- Actions cache: the runner serves it on ports 8089/8090 of the VM address; the VM firewall opens
  high ports from `docker0` only (`configuration.nix`).
- Workflows in this repo: `.forgejo/workflows/infra-image.yaml` (builds/pushes the `infra` image on changes to
  `tools/infra/**` etc.) and `updates.yaml` (hourly Renovate + `infra update-risk`; see skill `renovate-update-review`).
  Other apps (nightshift, mailarr, sites) have workflows in *their own* repos that push images Flux then follows.

## Cleanup (automatic, in `vms/runner/configuration.nix`)

- `docker-keep-lean` systemd timer (every 15 min): removes untagged images, stopped containers older than 1h, build cache
  older than 24h, and every older tag of an image (only the newest of each repository stays). At 80% disk it also removes
  every unused image and all build cache. Volumes stay. (A weekly `autoPrune` with `until=168h` used to be here: `until` is
  the image's build age, so it kept a week of rebuilt CI images and filled the disk.)
- `remove-test-leftovers` systemd timer (every 30 min): removes testcontainers older than 4h that cancelled jobs left
  behind. Change both in the NixOS module and deploy with `infra update runner` (user runs it).
- If the runner disk is full: prefer fixing the policy above (and `disk_size_gib` in the tfvars; disks only grow
  through plan/apply) rather than ad-hoc `docker system prune` on the VM. Pruning by hand is a live action: give the
  user the command, do not run it.

## sccache / build caches

The repo contains no sccache configuration (verified by search); caching is the Actions cache above and Docker
layer cache on the runner. If you add sccache, it belongs in the workflow of the repo that builds, with a bucket
and keys made via an `infra` command (skill `create-secret`), not hard-coded in the runner module.

## Writing a workflow (conventions from the existing ones)

- `runs-on: docker` (or the label you need); set `timeout-minutes`.
- Pin actions by commit digest with the version in a comment (`uses: actions/checkout@<sha> # v7`); Renovate maintains
  those (`helpers:pinGitHubActionDigests`). Pin container images by `tag@sha256:digest` when they hold tokens.
- Secrets only through `${{ secrets.NAME }}` repo secrets; pass via `env:` to the one step that needs them.
- The runner's Docker config is read-only: set `BUILDX_CONFIG: /tmp/buildx` for buildx.
- Images for the cluster: tag as the app's `ImagePolicy` expects (`<sha12>-<UTC timestamp>` for nightshift/mailarr) and
  push to `harbor.<internal domain>/registry/<name>`; Flux then updates the manifest (skill `publish-app`, step 5).
- A change to `tools/infra` triggers the `infra` image build; cluster CronJobs use `infra:latest`.

## Debugging a failing run

Read the run logs in the Forgejo UI (user) or ask for the log text. Check runner health read-only: the `runner`
VM's `systemctl status compose-runner` / `docker ps` over SSH is the user's; Prometheus-style metrics for VMs are in
Grafana. Registry problems: Harbor VM (`proxmox/vms/harbor/`).
