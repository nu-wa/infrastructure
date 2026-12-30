---
name: infra-tool-new-command
description: Add a new subcommand to the Rust infra tool in tools/infra (e.g. a command that generates new passwords/secrets and stores them encrypted without printing them). Use when automation is needed — automation goes into infra, never into shell scripts.
---

## Hard rules for every skill (see AGENTS.md rule 7 and 7a)

- **Never read credentials or private keys**: no sops/age/ssh-private-key/kubeconfig/talosconfig/`.env`/token/cookie contents, no `kubectl get secret -o ...`, no decrypting to "check". Public keys (`*.pub`) are fine.
- **If you do not understand what to do, ask the user** a short, specific question before acting. Do not guess, improvise a workaround, or read something sensitive to find out.

# Add an `infra` subcommand

Another agent may be refactoring `tools/infra` concurrently. Before editing: `git status tools/infra`,
re-read `tools/infra/src/main.rs` and `lib.rs`, and do not rewrite unrelated code. Check `infra --help`.

## Anatomy (verify against the current code; names may have moved)

- `tools/infra/src/lib.rs`: one `pub mod <name>;` per feature module.
- `tools/infra/src/main.rs`: `enum Commands` (clap derive; the `///` doc comment becomes the help text) and the
  `match` in `fn main()` dispatching `Commands::X => infra::<module>::run(...)`.
- `tools/infra/src/<module>.rs`: starts with a `//!` doc comment saying what the command does and what it
  never does; `pub fn run(...) -> anyhow::Result<()>`; unit tests in `#[cfg(test)] mod tests`.
- Helpers: `config::{repo_root, proxmox_dir, evaluate}`, `secretfile::{write, random, exists}`,
  `apps::encrypt_for` (encrypt JSON for age recipients), `nightshiftsecret::recipients_of(role)`,
  `prodsecrets::postgres_url`, `admin::ask` (no-echo prompt), `job` (STEP lines), `versions`, `volumes`.

## Steps

1. Create `tools/infra/src/<feature>.rs` with a `//!` header. Keep pure logic (building the manifest, parsing)
   in small functions that tests can call without a terminal, sops, kubectl or network.
2. Add `pub mod <feature>;` to `lib.rs` (keep alphabetical-ish order).
3. Add the variant to `Commands` in `main.rs` with a `///` description (first sentence is the one-line help), flags
   with `#[arg(long)]`, and a match arm.
4. Write unit tests (see `ntfysecret.rs`, `nightshiftsecret.rs`: parse the YAML you produce, assert keys; test
   token/password shape).
5. `cargo test --manifest-path tools/infra/Cargo.toml` and `mise run infra:build`; then
   `tools/infra/target/release/infra <command> --help` to check the help text.
6. If the command should run in the cluster (CronJob), it ships through the `infra` image
   (`tools/infra/Dockerfile`, built by `.forgejo/workflows/infra-image.yaml` on pushes touching `tools/infra/**`).
   Reference it from a manifest with `image: harbor.<domain>/registry/infra:latest`, `args: [<command>]` as in
   `flux/victoria-metrics/backup.yaml`.
7. Mention the command in docs only by name and "see `infra <cmd> --help`"; do not copy its flags into docs.
8. Update `AGENTS.md` / the relevant skill if the command changes a workflow.

## Template: a command that makes a new password/secret

Follow `ntfysecret.rs` (cluster-only) or `mailarrsecret.rs` (cluster + VM files):

```rust
//! `infra <app>-secret`: <what it makes>, encrypted. Nothing is printed or written unencrypted.
use anyhow::{bail, Result};
use serde_json::{json, Value};
use crate::secretfile::{self, random};

const FILE: &str = "<app>.yaml";           // -> secrets/<app>.yaml

fn manifest(password: &str) -> Value {      // pure: easy to test
    json!({"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
           "metadata": {"name": "<app>-secrets", "namespace": "<app>"},
           "stringData": {"password": password}})
}

pub fn run() -> Result<()> {
    if secretfile::exists(FILE) {
        bail!("delete secrets/{FILE} first to make new secrets");   // never overwrite silently
    }
    let password = hex::encode(random(24)?);                          // /dev/urandom
    let plain = serde_yaml::to_string(&manifest(&password))?;
    secretfile::write(FILE, &plain)    // pipes to `sops --encrypt`, writes secrets/<app>.yaml, lists it in secrets/kustomization.yaml
}
```

Rules for secret-handling code:
- Values go to `sops` over stdin (`secretfile::write`, `apps::encrypt_for`), never as argv, env vars on a
  child, temp files, `println!`, error messages or logs. Read every input before writing any file so a failure
  leaves nothing half-written (`nightshiftsecret.rs` does this).
- Need a user-chosen password: `admin::ask("...")` (reads `/dev/tty` without echo); enforce a minimum length.
- Refuse to overwrite existing secret files.
- Print only file names and what to commit ("Also commit proxmox/<file>").
- Need a value from the database VM config? `config::evaluate` of `local.configuration` reads tfvars (the user's
  machine has them; yours may not: tests must not depend on them).
- Destructive or live steps must be chained (golden rule) and idempotent ("safe to rerun") where possible.
- Add the new secret to `rotate.rs` `ITEMS` if it should be rotatable (skill `create-secret`).

Do not run the new command yourself against real files unless the user asked; hand them the command.
