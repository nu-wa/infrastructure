//! Library modules for the `infra` binary: one module per feature area.
//! `src/main.rs` holds the CLI definition and wires each subcommand to its module.

pub mod admin;
pub mod apps;
pub mod backup;
pub mod broker;
pub mod cilium;
pub mod clusterupgrade;
pub mod config;
pub mod forgejo;
pub mod host;
pub mod job;
pub mod lab;
pub mod labconfig;
pub mod labvm;
pub mod lease;
pub mod mailarrsecret;
pub mod mailcopy;
pub mod mailsetup;
pub mod metricsbackup;
pub mod monitoringsecrets;
pub mod nightshiftsecret;
pub mod ntfysecret;
pub mod password;
pub mod penpotsecret;
pub mod plan;
pub mod prodsecrets;
pub mod pve;
pub mod rebuild;
pub mod rotate;
pub mod secretfile;
pub mod site;
pub mod update;
pub mod updatecheck;
pub mod updaterisk;
pub mod versions;
pub mod volumes;
