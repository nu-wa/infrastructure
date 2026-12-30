use anyhow::Context;
use clap::{Args, Parser, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "infra",
    about = "Homelab infrastructure tooling (Proxmox, OpenTofu, Nix, Talos and Flux glue)",
    long_about = "Homelab infrastructure tooling in one static binary: provisioning with temporary Proxmox \
credentials (plan, apply, check), production and lab setup (prod, lab-apps, lab-vm, lab-rebuild), \
NixOS guest updates (update), secret generation and rotation, backups and upgrades, and CI helpers.\n\n\
Run `infra <command> --help` for a command's flags. `prod` steps are safe to rerun."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

/// Which deployment a provisioning command targets.
#[derive(Args, Clone)]
struct Target {
    /// Use the local lab workspace and lab inputs.
    #[arg(long)]
    lab: bool,
    /// tfvars file, relative to proxmox/ unless absolute.
    #[arg(long, default_value = "infrastructure.tfvars")]
    tfvars: String,
    /// Optional provisioning tfvars overlay (relative to proxmox/ unless absolute).
    #[arg(long)]
    provisioning_file: Option<String>,
}

/// SSH reachability for the PVE host, used by commands that connect to it.
#[derive(Args, Clone, Default)]
struct SshAccess {
    /// Your own account over NetBird instead of the recovery path (or INFRA_ADMIN=1).
    #[arg(long)]
    admin: bool,
    /// SSH config with the host aliases to use (default: generated for the target).
    #[arg(long)]
    ssh_config: Option<String>,
    /// SSH host alias of the PVE host, overriding the one in the SSH config.
    #[arg(long)]
    ssh_target: Option<String>,
}

/// Lifetime of the temporary PVE credentials, in seconds.
#[derive(Args, Clone)]
struct Lease {
    /// Seconds the temporary PVE credentials stay valid.
    #[arg(long, default_value_t = 3600)]
    ttl: u64,
}

#[derive(Subcommand)]
enum AppStep {
    /// Put Caddy's current root CA in lab.yaml and rebuild the guests that trust it.
    TrustCa,
    /// Prepare the NetBird client on this PC (WSL): writes the root scripts and prints the sudo line.
    WslSetup,
    /// Join the lab's NetBird from this PC as the lab test user and SSH to the workstation.
    /// Starts the client daemon with sudo (one password prompt) and removes it again afterwards.
    WslTest {
        /// Leave the client daemon and the hosts line in place afterwards.
        #[arg(long)]
        keep: bool,
        /// Which enrolled guest to SSH to.
        #[arg(long, default_value = "workstation")]
        target: String,
    },
    /// Turn a person off in Authentik and NetBird together (devices removed); `--undo` turns them back on.
    Offboard {
        /// Authentik username of the person.
        username: String,
        /// Turn the person back on instead of off.
        #[arg(long)]
        undo: bool,
    },
    /// Give every guest its own age key, so it can decrypt its secrets on every boot.
    Secrets,
    /// Start the Authentik server and worker.
    Authentik,
    /// Deliver NetBird's environment file and start it.
    Netbird,
    /// Create the NetBird owner and register Authentik as its identity provider.
    Link,
    /// Sign in to NetBird through Authentik as the lab admin.
    Verify,
    /// Set up the LDAP directory, enrol the workstation and create a test account.
    Directory,
    /// SSH and sudo on the workstation as the Authentik test account.
    SudoTest {
        /// Guest to test on.
        #[arg(default_value = "workstation")]
        role: String,
    },
    /// Directory login (Authentik password and code) on a guest.
    Login {
        /// Guest to sign in to.
        role: String,
    },
    /// Copy Caddy's current root CA into this machine's lab.yaml.
    PullCa,
    /// Lab: accounts in every Authentik group, and what each can reach (SSH, sudo, Kubernetes).
    AccessMatrix,
    /// Lab: bring up the single Talos node and its OIDC-enabled API server.
    Talos,
    /// Let the administrators group SSH to a NetBird-enrolled guest as the lab test user.
    SshPolicy {
        /// Enrolled guest to allow.
        role: String,
    },
    /// Rebuild one guest from the current configuration.
    Switch {
        /// Guest to rebuild.
        role: String,
    },
    /// Join a guest to NetBird with its SSH server enabled.
    Enroll {
        /// Guest to join to NetBird.
        role: String,
    },
    /// NetBird SSH from Caddy to the workstation, signed in through Authentik.
    SshTest,
    /// From the PC, once: set the workstation up to run deployments.
    Handoff,
    /// Store an encrypted copy of the OpenTofu state on the Proxmox host.
    BackupState,
    /// Fetch that copy back, before rebuilding from the PC.
    FetchState,
}

/// Production setup, in the order of proxmox/docs/operations.md. Safe to rerun.
#[derive(Subcommand)]
enum ProdStep {
    /// Write the SSH aliases to .cache/prod/ssh_config.
    Access {
        /// Your SSH key, if it is not one of SSH's default files.
        #[arg(long)]
        ssh_key: Option<PathBuf>,
    },
    /// First step on a freshly installed host: packages, storage, network, keys and WireGuard.
    HostSetup {
        /// Where the host answers, if not on its configured public address.
        #[arg(long)]
        address: Option<String>,
        /// SSH port of the host.
        #[arg(long, default_value_t = 22)]
        port: u16,
        /// Your SSH key, if it is not one of SSH's default files.
        #[arg(long)]
        ssh_key: Option<PathBuf>,
    },
    /// Second step, through WireGuard: the firewall and OpenTofu's access account.
    HostFirewall,
    /// Let administrators and tech sign in to the Proxmox page through Authentik.
    ProxmoxLogin,
    /// Build VM images and list them (or Talos nodes) for `infra plan`.
    Select {
        /// Image or Talos node names to build.
        #[arg(required = true)]
        names: Vec<String>,
    },
    /// Copy the listed images to the host, compressed.
    Upload,
    /// Give the named guests their age keys, so they decrypt their secrets at every boot.
    Secrets {
        /// Guests to give their age keys.
        #[arg(required = true)]
        roles: Vec<String>,
    },
    /// Start a restored or new Compose service: caddy, garage, forgejo, harbor or runner.
    Start {
        /// Service to start.
        role: String,
    },
    /// Start the Authentik server, then its worker.
    Authentik,
    /// Start NetBird.
    Netbird,
    /// Create the NetBird owner and register Authentik as its identity provider.
    Link,
    /// Sign in to NetBird through Authentik as akadmin. Run it before akadmin has a one-time code.
    Verify,
    /// Set up the LDAP directory and your own account.
    Directory,
    /// Join the router to NetBird.
    EnrollRouter,
    /// Create the NetBird network, access rules and private DNS from the configuration.
    Network,
    /// Make your account a NetBird administrator, after its first sign-in there.
    NetbirdAdmin,
    /// Directory login (Authentik password and code) on a guest.
    Login {
        /// Guest to sign in to.
        role: String,
    },
    /// Rebuild one guest from the current configuration.
    Switch {
        /// Guest to rebuild.
        role: String,
    },
    /// Turn a person off in Authentik and NetBird together; `--undo` turns them back on.
    Offboard {
        /// Authentik username of the person.
        username: String,
        /// Turn the person back on instead of off.
        #[arg(long)]
        undo: bool,
    },
    /// Make the read-only Proxmox token for the metrics exporter (recovery path, WireGuard up).
    PveMetrics,
    /// Restart services on a guest, to apply a secret that changed while their units did not.
    Restart {
        /// Guest to restart services on.
        role: String,
        /// systemd units to restart.
        #[arg(required = true)]
        units: Vec<String>,
    },
    /// Make Garage's bucket and key for the metrics backups, encrypted in secrets/vm-backup.yaml.
    MetricsBackupKey,
    /// Make Garage's buckets and keys for Mailarr's files and their copy, in secrets/mailarr-s3.yaml.
    MailarrStorageKey,
    /// Make Garage's bucket and key for Penpot's files, in secrets/penpot-s3.yaml.
    PenpotStorageKey,
    /// Make the CrowdSec web page's login (needs --admin).
    CrowdsecWebUi,
    /// Store an encrypted copy of the OpenTofu state on the Proxmox host.
    BackupState,
    /// Fetch that copy back.
    FetchState,
}

#[derive(Subcommand)]
enum RotateAction {
    /// Write the file to fill in (default: ~/.config/infrastructure/rotate.env).
    Template {
        /// File to write.
        file: Option<PathBuf>,
    },
    /// Change the secrets it names, in every encrypted file that holds them.
    Apply {
        /// File with the new secrets (default: ~/.config/infrastructure/rotate.env).
        file: Option<PathBuf>,
        /// Check that everything can be changed, and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum Commands {
    /// Replace secrets from a file, in every encrypted file that holds them (`template`, then `apply`).
    Rotate {
        #[command(subcommand)]
        action: RotateAction,
    },
    /// Set up production over SSH, one step at a time (see `infra prod --help`). Safe to rerun.
    Prod {
        /// Production variables file.
        #[arg(long, default_value = "proxmox/infrastructure.tfvars")]
        tfvars: PathBuf,
        /// File holding the VMs' recovery password; otherwise INFRA_SUDO_PASSWORD, or it is asked for.
        #[arg(long)]
        sudo_password_file: Option<PathBuf>,
        /// Your own account over NetBird instead of the recovery path (or INFRA_ADMIN=1).
        #[arg(long)]
        admin: bool,
        #[command(subcommand)]
        step: ProdStep,
    },
    /// Follow a background job's log: `status` for one line, `wait` until it ends.
    Job {
        #[command(subcommand)]
        action: JobAction,
    },
    /// Rebuild the whole lab from an empty disk (wipes it) and run every test, one `STEP` line per stage.
    LabRebuild {
        /// Continue from this step (after a failure) instead of wiping and starting over.
        #[arg(long)]
        from: Option<String>,
        /// Print the step names and stop.
        #[arg(long)]
        list: bool,
    },
    /// Set up lab applications over SSH. Safe to rerun.
    LabApps {
        #[command(subcommand)]
        step: AppStep,
    },
    /// CI: comment on the open update pull requests with their risk and security fixes.
    UpdateRisk,
    /// CI: check that the Flux manifests' ports, probes and network policies agree. Offline.
    UpdateCheck {
        /// The repository checkout.
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Copy the versions of these VMs from the example variables file, which Renovate updates,
    /// into infrastructure.tfvars.
    SyncVersions {
        /// VMs whose versions to copy.
        #[arg(required = true)]
        vms: Vec<String>,
    },
    /// Install or upgrade Cilium with the chart and values in flux/cilium. For a cluster without a pod
    /// network, once, before Flux is bootstrapped. Flux upgrades the release after that.
    CiliumInstall {
        /// Kubeconfig of the cluster. Defaults to $KUBECONFIG.
        #[arg(long)]
        kubeconfig: Option<PathBuf>,
    },
    /// The hourly job next to VictoriaMetrics: nightly and weekly backups to Garage, and when the
    /// volume is nearly full, a last backup and then every metric deleted. Runs in the cluster.
    MetricsBackup {
        /// VictoriaMetrics data directory.
        #[arg(long, default_value = "/victoria-metrics-data")]
        data: String,
        /// VictoriaMetrics HTTP address.
        #[arg(long, default_value = "http://vmsingle-victoria-metrics-k8s-stack:8428")]
        vm_url: String,
        /// Path of the vmbackup binary.
        #[arg(long, default_value = "/tools/vmbackup-prod")]
        vmbackup: String,
        /// Garage bucket for the backups.
        #[arg(long, default_value = "vm-backups")]
        bucket: String,
        /// Garage's S3 address.
        #[arg(long, env = "S3_ENDPOINT")]
        endpoint: String,
        /// Volume usage (percent) at which a last backup is made and the metrics are deleted.
        #[arg(long, default_value_t = 70)]
        limit_percent: u64,
        /// Hour (UTC) of the nightly backup.
        #[arg(long, default_value_t = 2)]
        nightly_hour: u64,
    },
    /// Put the metrics of a backup back. VictoriaMetrics is down while it runs.
    MetricsRestore {
        /// `latest`, `weekly/<date>` or `full/<date>`.
        #[arg(default_value = "latest")]
        from: String,
    },
    /// Move volumes to smaller ones, keeping their files. The apps are down while it runs.
    VolumeShrink {
        /// namespace/claim=size, with ,empty after the size to not copy the files.
        #[arg(required = true)]
        targets: Vec<String>,
    },
    /// Back up the unused Mailu volumes, then delete them.
    MailuRetire,
    /// Make the ntfy server's logins, encrypted, in secrets/ntfy.yaml.
    NtfySecret,
    /// Make Nightshift's database password and login secret, encrypted.
    NightshiftSecret,
    /// Make Mailarr's database password, login secret and session key, encrypted.
    MailarrSecret,
    /// Make Penpot's database password, session key and login secret, encrypted.
    PenpotSecret,
    /// Create the mail server's domains, DKIM keys and accounts. Needs kubectl, docker and openssl.
    MailSetup {
        /// Addresses and aliases to create (JSON, not in the repository).
        #[arg(long, default_value = "proxmox/mail-accounts.json")]
        accounts: PathBuf,
    },
    /// Copy Mailu's mail into the same accounts on Stalwart. Safe to run again.
    MailCopy {
        /// The accounts file `mail-setup` uses.
        #[arg(long, default_value = "proxmox/mail-accounts.json")]
        accounts: PathBuf,
        /// Only ask the cluster whether it would accept the job.
        #[arg(long)]
        dry_run: bool,
    },
    /// The mail domains' DNS records, compared with what is published.
    MailDns,
    /// Dump every database now and copy the dumps to this machine. Asks for your password and a code.
    BackupPull {
        /// Production variables file.
        #[arg(long, default_value = "proxmox/infrastructure.tfvars")]
        tfvars: PathBuf,
        /// Folder for the backups [default: ~/backups/infrastructure].
        #[arg(long)]
        into: Option<PathBuf>,
    },
    /// Upgrade Forgejo one release at a time, with a full backup on this machine before each.
    ForgejoUpgrade {
        /// Production variables file.
        #[arg(long, default_value = "proxmox/infrastructure.tfvars")]
        tfvars: PathBuf,
        /// Your own account over NetBird, asking for your password and code once per VM.
        #[arg(long)]
        admin: bool,
        /// Last release to go to [default: the newest of the running major version].
        #[arg(long, conflicts_with = "rollback")]
        to: Option<String>,
        /// Only the newest release of each major version on the way, not every one.
        #[arg(long, conflicts_with = "rollback")]
        skip_patches: bool,
        /// Put back the backup taken before this release, and the version that ran then.
        #[arg(long)]
        rollback: Option<String>,
        /// Folder for the backups [default: ~/backups/infrastructure/forgejo].
        #[arg(long)]
        into: Option<PathBuf>,
    },
    /// Upgrade Talos node by node, then Longhorn and Kubernetes, with backups and health gates.
    ClusterUpgrade {
        /// Show the steps and change nothing.
        #[arg(long)]
        plan: bool,
        /// Longhorn release to end on [default: the newest].
        #[arg(long)]
        longhorn: Option<String>,
        /// Kubernetes release to end on [default: the newest of the next minor version].
        #[arg(long)]
        kubernetes: Option<String>,
        /// Talos client config [default: ~/talos-cluster/talosconfig].
        #[arg(long)]
        talosconfig: Option<PathBuf>,
        /// Folder for the backups [default: ~/backups/infrastructure/cluster].
        #[arg(long)]
        into: Option<PathBuf>,
    },
    /// Update running NixOS guests one at a time; a guest that comes out unhealthy goes back.
    Update {
        /// Guests to update, in this order.
        #[arg(required = true)]
        roles: Vec<String>,
        /// The lab: its rendered config, SSH aliases and stored sudo password.
        #[arg(long, conflicts_with = "tfvars")]
        lab: bool,
        /// Your own account over NetBird, asking for your password and code on each guest.
        #[arg(long)]
        admin: bool,
        /// Production variables, e.g. proxmox/infrastructure.tfvars.
        #[arg(long, required_unless_present = "lab")]
        tfvars: Option<PathBuf>,
        /// SSH config with one host alias per role (default: your own).
        #[arg(long)]
        ssh_config: Option<PathBuf>,
        /// File holding the guests' sudo password; otherwise INFRA_SUDO_PASSWORD.
        #[arg(long)]
        sudo_password_file: Option<PathBuf>,
        /// Reboot a guest whose kernel changed, and check it again.
        #[arg(long)]
        reboot: bool,
        /// Minutes before a guest restores its old system unless the update is confirmed.
        #[arg(long, default_value_t = 15)]
        rollback_after: u32,
    },
    /// Print the audited PVE privilege requirements for a config and optional saved plan.
    PermissionPlan {
        /// Evaluated configuration JSON (as produced by config-export).
        #[arg(long)]
        config: PathBuf,
        /// Optional `tofu show -json` plan to derive write requirements from.
        #[arg(long)]
        plan: Option<PathBuf>,
    },
    /// Migrate an existing tfvars file into the YAML source of truth (one-time).
    ConfigImport {
        /// tfvars file to read.
        #[arg(long)]
        tfvars: PathBuf,
        /// YAML file to write.
        #[arg(long)]
        out: PathBuf,
    },
    /// Migrate the provisioning overlay into proxmox/lab.yaml (one-time).
    ConfigImportProvision {
        /// Provisioning tfvars overlay to read.
        #[arg(long)]
        overlay: PathBuf,
    },
    /// Render proxmox/lab.yaml into the OpenTofu variable file.
    ConfigRender,
    /// Create the production SOPS files and VM age keys. Prints names, never values.
    ProdSecrets {
        /// Folder with prod.env, db-dumps/ and restore/ from the old server.
        #[arg(long)]
        from: PathBuf,
    },
    /// Evaluate tfvars without providers and publish a content-addressed Nix input snapshot; prints its path.
    ConfigExport {
        /// tfvars file to evaluate (e.g. proxmox/lab.tfvars).
        #[arg(long)]
        tfvars: PathBuf,
    },
    /// OpenTofu plan with expiring, scoped PVE credentials; saves the plan for `apply`.
    Plan {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        ssh: SshAccess,
        #[command(flatten)]
        lease: Lease,
    },
    /// Apply the reviewed saved plan from `plan`, with expiring scoped PVE credentials.
    Apply {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        ssh: SshAccess,
        #[command(flatten)]
        lease: Lease,
    },
    /// Check refresh access with a temporary PVE identity, then delete it.
    Check {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        ssh: SshAccess,
    },
    /// Delete the obsolete permanent tofu@pve identity.
    DeleteLegacy {
        #[command(flatten)]
        target: Target,
    },
    /// Retry removal of expired lab API leases.
    Expire {
        #[command(flatten)]
        target: Target,
    },
    /// Lab image selection and SSH access config (check, image, select, update, access, pin-images).
    Lab {
        #[command(subcommand)]
        action: LabAction,
    },
    /// Local Proxmox VE lab VM: create (unattended install), start, stop, status, reset.
    LabVm {
        #[command(subcommand)]
        action: LabVmAction,
    },
    /// PVE-root broker operations; runs on the PVE host, reads a JSON request on stdin.
    Broker {
        /// Broker operation to run.
        action: String,
    },
    /// Validate or deliver the recovery password hash to new guests.
    BootstrapPassword {
        /// tfvars file to check (default: infrastructure.tfvars).
        #[arg(long)]
        tfvars: Option<String>,
        /// Optional provisioning tfvars overlay.
        #[arg(long)]
        provisioning_file: Option<String>,
        /// Run one OpenTofu-managed bootstrap resource (reads INFRA_BOOTSTRAP_GUEST).
        #[arg(long)]
        guest: bool,
    },
}

#[derive(Subcommand)]
enum JobAction {
    /// Print where the job is: running, done, failed or stalled.
    Status {
        /// Job log file.
        log: PathBuf,
        /// Seconds of silence after which a running job counts as stalled.
        #[arg(long, default_value_t = 300)]
        stall: u64,
    },
    /// Print each step as it starts; exit non-zero on failure or stall, zero only on success.
    Wait {
        /// Job log file.
        log: PathBuf,
        /// Seconds of silence after which a running job counts as stalled.
        #[arg(long, default_value_t = 300)]
        stall: u64,
    },
}

#[derive(Subcommand)]
enum LabVmAction {
    /// Create the lab VM disk and install PVE unattended from the ISO.
    Create,
    /// Start the installed lab VM and wait for SSH.
    Start,
    /// Power off the lab VM through QMP.
    Stop,
    /// Show QEMU, SSH and PVE state.
    Status,
    /// Install the lab key (via the root password if needed) and run the guide's
    /// post-install setup on an already installed lab VM.
    Bootstrap,
    /// Stop the lab VM and delete its disk.
    Reset {
        /// Confirm that the lab disk may be deleted.
        #[arg(long)]
        yes: bool,
    },
    /// Send key presses to the running lab VM (QEMU qcodes, e.g. down ret ctrl-x).
    Keys {
        /// QEMU qcodes, in order.
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Save the running lab VM's screen as PNG.
    Screenshot {
        /// PNG file to write.
        file: PathBuf,
    },
    /// Check the lab host over the recovery tunnel; fails and saves a screenshot if it does not answer.
    Health,
    /// Set up host networking, keys, sshd and the WireGuard recovery tunnel (needs `lab check` first).
    HostNetwork,
    /// Before the firewall: stream the selected images into Proxmox over the fast path.
    PreloadImages,
    /// Over the tunnel: enable the host firewall and install the access broker.
    HostFirewall,
}

#[derive(Subcommand)]
enum LabAction {
    /// Validate lab inputs and evaluate bootstrap NixOS systems without contacting PVE.
    Check,
    /// Build one lab image and record its artifact metadata.
    Image {
        /// Guest role to build.
        role: String,
    },
    /// Append a built lab VM without removing earlier selections.
    Select {
        /// Guest role already built.
        role: String,
    },
    /// Build a system closure and print its guest update commands.
    Update {
        /// Guest role to build.
        role: String,
    },
    /// Generate SSH aliases for the PVE recovery tunnel and lab guests.
    Access {
        /// Generate guest DNS aliases through the workstation.
        #[arg(long)]
        workstation: bool,
    },
    /// Pin metadata for existing lab image selections.
    PinImages,
}

fn read_json(path: &PathBuf) -> anyhow::Result<serde_json::Value> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    serde_json::from_reader(file).with_context(|| format!("parsing {}", path.display()))
}

fn provision_args(
    action: &str,
    target: Target,
    ssh: SshAccess,
    ttl: u64,
) -> infra::lease::ProvisionArgs {
    infra::lease::ProvisionArgs {
        action: action.to_string(),
        lab: target.lab,
        tfvars: target.tfvars,
        provisioning_file: target.provisioning_file,
        ssh_config: ssh.ssh_config,
        ssh_target: ssh.ssh_target,
        admin: !target.lab && infra::admin::wanted(ssh.admin),
        ttl,
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    // /tmp is often RAM-backed; the Proxmox provider writes multi-GB upload files to TMPDIR.
    if let Some(root) = infra::config::try_repo_root() {
        let tmp = root.join(".cache/tmp");
        std::fs::create_dir_all(&tmp)?;
        std::env::set_var("TMPDIR", &tmp);
    }
    // Keep the OpenTofu variable file in step with proxmox/lab.yaml before any command runs.
    infra::labconfig::render_default()?;
    match cli.command {
        Commands::PermissionPlan { config, plan } => {
            let config = read_json(&config)?;
            let plan = plan.map(|p| read_json(&p)).transpose()?;
            let requirements = infra::plan::requirements(&config, plan.as_ref())?;
            println!("{}", serde_json::to_string_pretty(&requirements)?);
            Ok(())
        }
        Commands::ConfigImport { tfvars, out } => infra::labconfig::import(&tfvars, &out),
        Commands::ConfigImportProvision { overlay } => infra::labconfig::import_provision(&overlay),
        Commands::ProdSecrets { from } => infra::prodsecrets::run(&from),
        Commands::ConfigRender => infra::labconfig::render_default(),
        Commands::Rotate { action } => {
            let or_default = |file: Option<PathBuf>| file.map_or_else(infra::rotate::default_file, Ok);
            match action {
                RotateAction::Template { file } => infra::rotate::template(&or_default(file)?),
                RotateAction::Apply { file, dry_run } => infra::rotate::apply(&or_default(file)?, dry_run),
            }
        }
        Commands::Job { action } => match action {
            JobAction::Status { log, stall } => infra::job::status(&log, stall),
            JobAction::Wait { log, stall } => infra::job::wait(&log, stall),
        },
        Commands::LabRebuild { from, list } => infra::rebuild::run(from, list),
        Commands::Prod { tfvars, sudo_password_file, admin, step } => {
            let admin = infra::admin::wanted(admin);
            if admin && matches!(step, ProdStep::HostSetup { .. } | ProdStep::HostFirewall | ProdStep::PveMetrics) {
                anyhow::bail!("this step can cut off the way you came in: run it through the recovery path, without --admin");
            }
            infra::site::use_production(&tfvars, sudo_password_file, admin)?;
            match step {
                ProdStep::Access { ssh_key } => infra::site::site().write_ssh_config(ssh_key.as_deref()),
                ProdStep::HostSetup { address, port, ssh_key } => infra::host::setup(address, port, ssh_key.as_deref()),
                ProdStep::HostFirewall => infra::host::firewall(),
                ProdStep::ProxmoxLogin => infra::host::login(),
                ProdStep::Select { names } => infra::host::select(&names),
                ProdStep::Upload => infra::host::upload(),
                ProdStep::Secrets { roles } => infra::apps::give_secrets(&roles.iter().map(String::as_str).collect::<Vec<_>>()),
                ProdStep::Start { role } => infra::apps::start(&role),
                ProdStep::Authentik => infra::apps::authentik(),
                ProdStep::Netbird => infra::apps::netbird(),
                ProdStep::Link => infra::apps::link(),
                ProdStep::Verify => infra::apps::verify(),
                ProdStep::Directory => infra::apps::directory(),
                ProdStep::EnrollRouter => infra::apps::enroll_router(),
                ProdStep::Network => infra::apps::network(),
                ProdStep::PveMetrics => infra::monitoringsecrets::pve_metrics(),
                ProdStep::Restart { role, units } => infra::apps::restart(&role, &units),
                ProdStep::MetricsBackupKey => infra::apps::metrics_backup_key(),
                ProdStep::MailarrStorageKey => infra::apps::mailarr_storage_key(),
                ProdStep::PenpotStorageKey => infra::apps::penpot_storage_key(),
                ProdStep::CrowdsecWebUi => infra::monitoringsecrets::crowdsec_web_ui(),
                ProdStep::NetbirdAdmin => infra::apps::netbird_admin(),
                ProdStep::Login { role } => infra::apps::login(&role),
                ProdStep::Switch { role } => infra::apps::switch(&role),
                ProdStep::Offboard { username, undo } => infra::apps::offboard(&username, undo),
                ProdStep::BackupState => infra::apps::backup_state(),
                ProdStep::FetchState => infra::apps::fetch_state(),
            }
        }
        Commands::LabApps { step } => match step {
            AppStep::Secrets => infra::apps::secrets(),
            AppStep::TrustCa => infra::apps::trust_ca(),
            AppStep::PullCa => infra::apps::pull_ca(),
            AppStep::AccessMatrix => infra::apps::access_matrix(),
            AppStep::Talos => infra::apps::talos(),
            AppStep::Authentik => infra::apps::authentik(),
            AppStep::Netbird => infra::apps::netbird(),
            AppStep::Link => infra::apps::link(),
            AppStep::Verify => infra::apps::verify(),
            AppStep::Directory => infra::apps::directory(),
            AppStep::Handoff => infra::apps::handoff(),
            AppStep::BackupState => infra::apps::backup_state(),
            AppStep::FetchState => infra::apps::fetch_state(),
            AppStep::SshTest => infra::apps::ssh_test(),
            AppStep::WslSetup => infra::apps::wsl_setup(),
            AppStep::WslTest { keep, target } => infra::apps::wsl_test(keep, &target),
            AppStep::Offboard { username, undo } => infra::apps::offboard(&username, undo),
            AppStep::SudoTest { role } => infra::apps::sudo_test(&role),
            AppStep::Login { role } => infra::apps::login(&role),
            AppStep::SshPolicy { role } => infra::apps::ssh_policy(&role),
            AppStep::Switch { role } => infra::apps::switch(&role),
            AppStep::Enroll { role } => infra::apps::enroll(&role),
        },
        Commands::ConfigExport { tfvars } => {
            let snapshot = infra::config::export(&tfvars, true)?;
            println!("{}", snapshot.display());
            Ok(())
        }
        Commands::Plan { target, ssh, lease } => {
            infra::lease::run(provision_args("plan", target, ssh, lease.ttl))
        }
        Commands::Apply { target, ssh, lease } => {
            infra::lease::run(provision_args("apply", target, ssh, lease.ttl))
        }
        Commands::Check { target, ssh } => {
            infra::lease::run(provision_args("check", target, ssh, 3600))
        }
        Commands::DeleteLegacy { target } => {
            infra::lease::run(provision_args("delete-legacy", target, SshAccess::default(), 3600))
        }
        Commands::Expire { target } => {
            infra::lease::run(provision_args("expire", target, SshAccess::default(), 3600))
        }
        Commands::UpdateRisk => infra::updaterisk::run(),
        Commands::UpdateCheck { root } => infra::updatecheck::run(&root),
        Commands::SyncVersions { vms } => infra::versions::run(&vms),
        Commands::CiliumInstall { kubeconfig } => infra::cilium::run(kubeconfig.as_deref()),
        Commands::MetricsBackup { data, vm_url, vmbackup, bucket, endpoint, limit_percent, nightly_hour } => {
            infra::metricsbackup::run(&infra::metricsbackup::Settings { data, vm_url, vmbackup, bucket, endpoint, limit_percent, nightly_hour })
        }
        Commands::MetricsRestore { from } => infra::volumes::restore_metrics(&from),
        Commands::VolumeShrink { targets } => infra::volumes::shrink(&targets),
        Commands::MailuRetire => infra::volumes::retire_mailu(),
        Commands::NtfySecret => infra::ntfysecret::run(),
        Commands::NightshiftSecret => infra::nightshiftsecret::run(),
        Commands::MailarrSecret => infra::mailarrsecret::run(),
        Commands::PenpotSecret => infra::penpotsecret::run(),
        Commands::MailSetup { accounts } => infra::mailsetup::run(&accounts),
        Commands::MailCopy { accounts, dry_run } => infra::mailcopy::run(&accounts, dry_run),
        Commands::MailDns => infra::mailsetup::dns(),
        Commands::ClusterUpgrade { plan, longhorn, kubernetes, talosconfig, into } => {
            infra::clusterupgrade::run(plan, longhorn.as_deref(), kubernetes.as_deref(), talosconfig, into)
        }
        Commands::BackupPull { tfvars, into } => infra::backup::run(&tfvars, into),
        Commands::ForgejoUpgrade { tfvars, admin, to, skip_patches, rollback, into } => {
            infra::site::use_production(&tfvars, None, infra::admin::wanted(admin))
                .and_then(|()| infra::forgejo::run(to.as_deref(), rollback.as_deref(), skip_patches, into))
        }
        Commands::Update { roles, lab, admin, tfvars, ssh_config, sudo_password_file, reboot, rollback_after } => {
            update(&roles, lab, !lab && infra::admin::wanted(admin), tfvars, ssh_config, sudo_password_file, reboot, rollback_after)
        }
        Commands::Lab { action } => match action {
            LabAction::Check => infra::lab::check(),
            LabAction::Image { role } => infra::lab::image(&role),
            LabAction::Select { role } => infra::lab::select(&role),
            LabAction::Update { role } => infra::lab::update(&role),
            LabAction::Access { workstation } => infra::lab::access(workstation),
            LabAction::PinImages => infra::lab::pin_images(),
        },
        Commands::LabVm { action } => {
            let lab = infra::labvm::Lab::new()?;
            match action {
                LabVmAction::Create => lab.create(),
                LabVmAction::Start => lab.start(),
                LabVmAction::Stop => lab.stop(),
                LabVmAction::Status => lab.status(),
                LabVmAction::Bootstrap => lab.bootstrap_existing(),
                LabVmAction::Reset { yes } => lab.reset(yes),
                LabVmAction::Keys { keys } => lab.send_keys(&keys),
                LabVmAction::Screenshot { file } => lab.screenshot(&file),
                LabVmAction::Health => lab.health(),
                LabVmAction::HostNetwork => lab.host_network(),
                LabVmAction::PreloadImages => lab.preload_images(),
                LabVmAction::HostFirewall => lab.host_firewall(),
            }
        }
        Commands::Broker { action } => {
            let stdin_json = if infra::broker::takes_stdin(&action) { infra::broker::read_stdin_json()? } else { None };
            infra::broker::run(&action, stdin_json)
        }
        Commands::BootstrapPassword { tfvars, provisioning_file, guest } => {
            if guest {
                let env = std::env::var("INFRA_BOOTSTRAP_GUEST").context("INFRA_BOOTSTRAP_GUEST")?;
                let guest: serde_json::Value = serde_json::from_str(&env)?;
                let hash = infra::password::read_hash(
                    Path::new(guest["source"].as_str().context("source")?),
                    guest["fingerprint"].as_str(),
                )?;
                let token = std::env::var("PROXMOX_VE_API_TOKEN")
                    .context("OpenTofu password bootstrap requires its temporary PVE API token")?;
                let endpoint = guest["endpoint"].as_str().context("endpoint")?;
                // Lab endpoints use a self-signed certificate; only the lab config enables that.
                let policy = if guest["local_tls"].as_bool().unwrap_or(false) {
                    let host = endpoint.split("://").nth(1).unwrap_or(endpoint).split(['/', ':']).next().unwrap_or("");
                    infra::pve::TlsPolicy::lab(endpoint, host)?
                } else {
                    infra::pve::TlsPolicy::production()
                };
                let api = infra::pve::Api::new(endpoint, &token, policy)?;
                infra::password::seed_guest(
                    &api,
                    guest["node"].as_str().context("node")?,
                    guest["role"].as_str().context("role")?,
                    guest["vm_id"].as_i64().context("vm_id")?,
                    guest["name"].as_str().context("name")?,
                    guest["destination"].as_str().context("destination")?,
                    &hash,
                )
            } else {
                infra::password::check_local(
                    &tfvars.unwrap_or_else(|| "infrastructure.tfvars".to_string()),
                    provisioning_file.as_deref(),
                )
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn update(
    roles: &[String],
    lab: bool,
    admin: bool,
    tfvars: Option<PathBuf>,
    ssh_config: Option<PathBuf>,
    sudo_password_file: Option<PathBuf>,
    reboot: bool,
    rollback_minutes: u32,
) -> anyhow::Result<()> {
    let root = infra::config::repo_root();
    let lab_password = || std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/proxmox-lab/recovery-password"));
    let password_file = sudo_password_file.or_else(|| lab.then(lab_password).flatten());
    let sudo_password = match password_file {
        _ if admin => String::new(),
        Some(file) => std::fs::read_to_string(&file)?,
        None => match std::env::var("INFRA_SUDO_PASSWORD") {
            Ok(password) if !password.is_empty() => password,
            _ => infra::admin::ask("Recovery password of the VMs: ")?,
        },
    };
    let tfvars = tfvars.unwrap_or_else(infra::labconfig::rendered_path);
    let (ssh_config, host_prefix) = if admin {
        let (own, prefix) = infra::site::admin_ssh(&tfvars)?;
        (ssh_config.or(Some(own)), prefix)
    } else {
        (ssh_config.or_else(|| lab.then(|| root.join(".cache/lab/ssh_config"))), if lab { "lab-".into() } else { String::new() })
    };
    let options = infra::update::Options {
        tfvars,
        ssh_config,
        host_prefix,
        admin,
        sudo_password: sudo_password.trim_end_matches('\n').to_string(),
        reboot,
        rollback_minutes,
    };
    infra::update::run(roles, &options)
}
