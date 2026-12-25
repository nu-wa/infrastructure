//! Audited permission mapping for the pinned VM/file resources — a port of
//! `proxmox/permission-plan.py`. Pure functions over the evaluated config and
//! an optional `tofu show -json` plan; no I/O, no network.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

/// Privilege groups from the pinned `proxmox/host/permissions.json` manifest.
fn privileges() -> &'static Value {
    static P: OnceLock<Value> = OnceLock::new();
    P.get_or_init(|| {
        serde_json::from_str(include_str!("../../../proxmox/host/permissions.json"))
            .expect("permissions.json is valid JSON")
    })
}

/// PVE field group for a VM attribute, mirroring VM_GROUPS in the Python tool.
fn vm_group(field: &str) -> Option<&'static str> {
    Some(match field {
        "cpu" => "vm_cpu",
        "memory" => "vm_memory",
        "disk" | "efi_disk" | "boot_order" => "vm_disk",
        "scsi_hardware" | "machine" | "acpi" | "tablet_device" | "vga" | "serial_device" => {
            "vm_hardware"
        }
        "agent" | "bios" | "description" | "name" | "on_boot" | "protection" | "startup"
        | "keyboard_layout" | "operating_system" | "tags" => "vm_options",
        "network_device" => "vm_network",
        "cdrom" => "vm_cdrom",
        "started" => "vm_power",
        _ => return None,
    })
}

/// Computed outputs and local provider behavior that do not configure PVE privileges.
fn is_local_field(field: &str) -> bool {
    matches!(
        field,
        "id" | "ipv4_addresses" | "ipv6_addresses" | "mac_addresses" | "network_interface_names"
            | "reboot" | "reboot_after_update" | "migrate" | "stop_on_destroy" | "purge_on_destroy"
            | "delete_unreferenced_disks_on_destroy" | "timeout_clone" | "timeout_create"
            | "timeout_migrate" | "timeout_move_disk" | "timeout_reboot" | "timeout_shutdown_vm"
            | "timeout_start_vm" | "timeout_stop_vm"
    )
}

/// JSON truthiness matching Python's (null/0/false/""/[]/{} are falsy).
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Map `.get` with missing == null, matching Python dict.get semantics.
fn get<'a>(map: &'a Value, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|v| !v.is_null())
}

#[derive(Debug, serde::Serialize)]
pub struct Requirements {
    pub paths: BTreeMap<String, BTreeSet<String>>,
    pub storages: BTreeMap<String, BTreeSet<String>>,
    /// Resources this plan destroys or replaces. Applying them needs an explicit confirmation.
    pub destructive: Vec<String>,
}

fn need(paths: &mut BTreeMap<String, BTreeSet<String>>, path: &str, group: &str) {
    let set = paths.entry(path.to_string()).or_default();
    if let Some(privs) = privileges().get(group).and_then(Value::as_array) {
        for p in privs {
            if let Some(p) = p.as_str() {
                set.insert(p.to_string());
            }
        }
    }
}

fn storage(
    paths: &mut BTreeMap<String, BTreeSet<String>>,
    storages: &mut BTreeMap<String, BTreeSet<String>>,
    name: &str,
    content: &str,
) {
    need(paths, &format!("/storage/{name}"), "storage_read");
    storages
        .entry(name.to_string())
        .or_default()
        .insert(content.to_string());
}

fn network(
    paths: &mut BTreeMap<String, BTreeSet<String>>,
    nic: &Value,
) -> Result<()> {
    let bridge = get(nic, "bridge")
        .and_then(Value::as_str)
        .context("network device is missing its bridge")?;
    let mut path = format!("/sdn/zones/localnetwork/{bridge}");
    if let Some(vlan) = get(nic, "vlan_id").and_then(Value::as_u64).filter(|&v| v > 0) {
        path.push_str(&format!("/{vlan}"));
    }
    need(paths, &path, "network_use");
    Ok(())
}

fn actions(resource: &Value) -> Result<Vec<String>> {
    resource["change"]["actions"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .context("resource change has no actions array")
}

/// Derive the exact-path PVE ACL requirements for the selected resources, and
/// for the proposed writes when a saved plan is given. Destructive or
/// unaudited changes are refused.
pub fn requirements(config: &Value, plan: Option<&Value>) -> Result<Requirements> {
    let mut paths: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut storages: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut destructive: Vec<String> = Vec::new();

    let node = config["proxmox"]["node_name"]
        .as_str()
        .context("config.proxmox.node_name is missing")?;
    need(&mut paths, &format!("/nodes/{node}"), "node_read");

    let selected = &config["provision"];
    let nixos_selected = get(selected, "nixos").and_then(Value::as_object);
    let talos_selected = get(selected, "talos").and_then(Value::as_array);

    if let Some(map) = nixos_selected.filter(|m| !m.is_empty()) {
        let store = config["proxmox"]["image_datastore_id"]
            .as_str()
            .context("config.proxmox.image_datastore_id is missing")?;
        storage(&mut paths, &mut storages, store, "import");
        for role in map.keys() {
            let vm_id = &config["vms"][role]["vm_id"];
            need(&mut paths, &format!("/vms/{vm_id}"), "vm_read");
        }
    }
    if let Some(list) = talos_selected.filter(|l| !l.is_empty()) {
        let store = config["proxmox"]["iso_datastore_id"]
            .as_str()
            .context("config.proxmox.iso_datastore_id is missing")?;
        storage(&mut paths, &mut storages, store, "iso");
        for name in list.iter().filter_map(Value::as_str) {
            let vm_id = &config["talos"]["nodes"][name]["vm_id"];
            need(&mut paths, &format!("/vms/{vm_id}"), "vm_read");
        }
    }
    if nixos_selected.is_some_and(|m| !m.is_empty())
        || talos_selected.is_some_and(|l| !l.is_empty())
    {
        let store = config["proxmox"]["disk_datastore_id"]
            .as_str()
            .context("config.proxmox.disk_datastore_id is missing")?;
        storage(&mut paths, &mut storages, store, "images");
    }

    let Some(plan) = plan else {
        return Ok(Requirements { paths, storages, destructive: Vec::new() });
    };

    let changes = plan["resource_changes"]
        .as_array()
        .context("plan has no resource_changes array")?;
    for resource in changes {
        if get(resource, "mode").and_then(Value::as_str).unwrap_or("managed") != "managed" {
            continue;
        }
        let address = resource["address"].as_str().unwrap_or("<unknown>");
        let actions = actions(resource)?;
        let change = &resource["change"];
        let after = change.get("after").cloned().unwrap_or(json!({}));
        let before = change.get("before").cloned().unwrap_or(json!({}));

        // Replacing/removing a bootstrap receipt never deletes the VM or removes
        // its permanent recovery password.
        if resource["type"] == "terraform_data"
            && get(resource, "name").and_then(Value::as_str) == Some("recovery_password")
            && config["vms"]
                .as_object()
                .map(|vms| {
                    vms.keys().any(|role| {
                        address
                            == format!(
                                "terraform_data.recovery_password[{}]",
                                serde_json::to_string(role).unwrap()
                            )
                    })
                })
                .unwrap_or(false)
        {
            let allowed: BTreeSet<&str> = ["create", "delete", "update", "no-op"].into();
            if !actions.iter().all(|a| allowed.contains(a.as_str())) {
                bail!("Unaudited recovery bootstrap action");
            }
            if actions.iter().any(|a| a == "create") {
                let role = resource["index"].as_str().context("recovery resource index")?;
                let Some(guest) = get(selected, "nixos").and_then(|n| n.get(role)) else {
                    bail!("Password bootstrap requires a selected, started NixOS VM");
                };
                if !truthy(&guest["started"]) {
                    bail!("Password bootstrap requires a selected, started NixOS VM");
                }
                let vm_id = &config["vms"][role]["vm_id"];
                need(&mut paths, &format!("/vms/{vm_id}"), "vm_bootstrap");
            }
            continue;
        }

        // A destroy or replacement is allowed, but it is recorded for an explicit
        // confirmation and the lease covers only the exact VM and disk datastores.
        let replacement = actions == ["delete", "create"];
        if actions.iter().any(|a| a == "delete") {
            destructive.push(address.to_string());
            if resource["type"] == "proxmox_virtual_environment_vm" {
                let old_id = before["vm_id"]
                    .as_i64()
                    .filter(|&id| id >= 100)
                    .context("destroyed VM ID must be known")?;
                need(&mut paths, &format!("/vms/{old_id}"), "vm_create");
                for disk in before["disk"].as_array().into_iter().flatten().chain(before["efi_disk"].as_array().into_iter().flatten()) {
                    if let Some(store) = disk["datastore_id"].as_str() {
                        storage(&mut paths, &mut storages, store, "images");
                        need(&mut paths, &format!("/storage/{store}"), "storage_allocate");
                    }
                }
            } else if resource["type"] == "proxmox_virtual_environment_file" {
                let store = before["datastore_id"].as_str().context("destroyed upload is missing datastore_id")?;
                let content = before["content_type"].as_str().unwrap_or("import");
                storage(&mut paths, &mut storages, store, content);
                need(&mut paths, &format!("/storage/{store}"), "storage_upload");
            } else {
                bail!("No destroy audit exists for {}; refusing to guess", resource["type"].as_str().unwrap_or("<unknown>"));
            }
        }
        if actions == ["no-op"] || actions == ["read"] {
            continue;
        }
        if actions == ["delete"] {
            continue;
        }
        if actions != ["create"] && actions != ["update"] && !replacement {
            bail!("Unaudited action on {address}");
        }
        if get(&after, "node_name").and_then(Value::as_str) != Some(node) {
            bail!("Node migration or an unexpected target node requires a separate permission audit");
        }

        if resource["type"] == "proxmox_virtual_environment_file" {
            let content_type = get(&after, "content_type").and_then(Value::as_str);
            if !(actions == ["create"] || replacement) || !matches!(content_type, Some("import") | Some("iso")) {
                bail!("Only new local import/ISO uploads are audited; file replacement/deletion is blocked");
            }
            if after.get("overwrite").cloned().unwrap_or(Value::Null) != Value::Bool(false) {
                bail!("Image uploads must retain overwrite=false");
            }
            let name = get(&after, "datastore_id")
                .and_then(Value::as_str)
                .context("upload is missing datastore_id")?;
            storage(&mut paths, &mut storages, name, content_type.unwrap());
            need(&mut paths, &format!("/storage/{name}"), "storage_upload");
            continue;
        }
        if resource["type"] != "proxmox_virtual_environment_vm" {
            bail!(
                "No permission audit exists for {}; refusing to guess",
                resource["type"].as_str().unwrap_or("<unknown>")
            );
        }

        let vm_id = after["vm_id"]
            .as_i64()
            .filter(|&id| id >= 100)
            .context("VM ID must be known before granting a scoped lease")?;
        let path = format!("/vms/{vm_id}");
        need(&mut paths, &path, "vm_read");
        if !before.as_object().is_none_or(|m| m.is_empty())
            && (before.get("vm_id").and_then(Value::as_i64) != Some(vm_id)
                || get(&before, "node_name").and_then(Value::as_str) != Some(node))
        {
            bail!("VM identity/node replacement is blocked");
        }
        for field in ["pool_id", "initialization", "hostpci", "hostpci_device"] {
            if get(&after, field).is_some_and(truthy) {
                bail!("Pools, Cloud-init, and passthrough are outside these modules' audited workflow");
            }
        }

        let changed: BTreeSet<String> = if actions == ["create"] {
            // Creation audits every configurable group.
            [
                "vm_create", "vm_cpu", "vm_memory", "vm_disk", "vm_hardware", "vm_options",
            ]
            .iter()
            .for_each(|g| need(&mut paths, &path, g));
            vm_group_fields()
        } else {
            need(&mut paths, &path, "vm_options");
            let mut keys: BTreeSet<String> = before
                .as_object()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            keys.extend(
                after
                    .as_object()
                    .map(|m| m.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default(),
            );
            let changed: BTreeSet<String> = keys
                .into_iter()
                .filter(|k| get(&before, k) != get(&after, k))
                .collect();
            let unknown: Vec<&String> = changed
                .iter()
                .filter(|k| {
                    vm_group(k).is_none()
                        && !is_local_field(k)
                        && !matches!(k.as_str(), "node_name" | "vm_id")
                })
                .collect();
            if !unknown.is_empty() {
                let mut names: Vec<&str> = unknown.iter().map(|s| s.as_str()).collect();
                names.sort_unstable();
                bail!("Changed VM fields need a permission audit: {}", names.join(", "));
            }
            for key in &changed {
                if let Some(group) = vm_group(key) {
                    need(&mut paths, &path, group);
                }
            }
            changed
        };

        if changed.contains("startup")
            && (get(&after, "startup").is_some_and(truthy) || get(&before, "startup").is_some_and(truthy))
        {
            need(&mut paths, "/", "root_startup");
        }
        if truthy(&after["started"]) || truthy(&before["started"]) {
            need(&mut paths, &path, "vm_power");
        }
        if changed.contains("cdrom")
            && (get(&after, "cdrom").is_some_and(truthy) || get(&before, "cdrom").is_some_and(truthy))
        {
            need(&mut paths, &path, "vm_cdrom");
        }
        if changed.contains("network_device") {
            for nic in after
                .get("network_device")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .chain(before.get("network_device").and_then(Value::as_array).into_iter().flatten())
            {
                network(&mut paths, nic)?;
            }
            if get(&after, "network_device").is_some_and(truthy)
                || get(&before, "network_device").is_some_and(truthy)
            {
                need(&mut paths, &path, "vm_network");
            }
        }

        if actions == ["update"] {
            let old_disks = disks_by_interface(&before);
            let new_disks = disks_by_interface(&after);
            for (interface, old) in &old_disks {
                let Some(new) = new_disks.get(interface) else {
                    bail!("Disk removal/shrinking is blocked");
                };
                if new.get("size").and_then(Value::as_u64).unwrap_or(0)
                    < old.get("size").and_then(Value::as_u64).unwrap_or(0)
                {
                    bail!("Disk removal/shrinking is blocked");
                }
                for key in [
                    "datastore_id",
                    "file_format",
                    "path_in_datastore",
                    "file_id",
                    "import_from",
                ] {
                    if get(old, key).is_some() && get(old, key) != get(new, key) {
                        bail!("Existing boot/data disk relocation or source replacement is blocked");
                    }
                }
            }
            if get(&before, "efi_disk").is_some() && get(&after, "efi_disk").is_none() {
                bail!("EFI disk removal is blocked");
            }
        }
        if actions == ["create"] || changed.contains("disk") || changed.contains("efi_disk") {
            let old = disks_by_interface(&before);
            let mut allocations: Vec<&Value> = after
                .get("disk")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|disk| {
                    let interface = disk.get("interface").and_then(Value::as_str).unwrap_or("");
                    match old.get(interface) {
                        None => true,
                        Some(o) => {
                            disk.get("size").and_then(Value::as_u64).unwrap_or(0)
                                > o.get("size").and_then(Value::as_u64).unwrap_or(0)
                        }
                    }
                })
                .collect();
            if get(&before, "efi_disk").is_none() {
                // `tofu show -json` encodes efi_disk as a one-element list, not an object.
                if let Some(efi) = get(&after, "efi_disk") {
                    let efi = efi.as_array().and_then(|list| list.first()).unwrap_or(efi);
                    allocations.push(efi);
                }
            } else if get(&before, "efi_disk") != get(&after, "efi_disk") {
                bail!("Existing EFI disk replacement is blocked");
            }
            for disk in allocations {
                let name = disk
                    .get("datastore_id")
                    .and_then(Value::as_str)
                    .context("allocated disk is missing datastore_id")?;
                storage(&mut paths, &mut storages, name, "images");
                need(&mut paths, &format!("/storage/{name}"), "storage_allocate");
            }
        }
    }
    Ok(Requirements { paths, storages, destructive })
}

fn vm_group_fields() -> BTreeSet<String> {
    [
        "cpu", "memory", "disk", "efi_disk", "boot_order", "scsi_hardware", "machine", "acpi",
        "tablet_device", "vga", "serial_device", "agent", "bios", "description", "name", "on_boot",
        "protection", "startup", "keyboard_layout", "operating_system", "tags", "network_device",
        "cdrom", "started",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn disks_by_interface(vm: &Value) -> BTreeMap<String, Value> {
    vm.get("disk")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|d| {
            d.get("interface")
                .and_then(Value::as_str)
                .map(|i| (i.to_string(), d.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> Value {
        json!({
            "proxmox": {
                "node_name": "pve-lab",
                "image_datastore_id": "local",
                "iso_datastore_id": "local",
                "disk_datastore_id": "local-lvm"
            },
            "provision": {
                "nixos": {"router": {"started": true}, "workstation": {"started": false}},
                "talos": []
            },
            "vms": {"router": {"vm_id": 100}, "workstation": {"vm_id": 200}},
            "networks": {
                "wan": {"bridge": "vmbr1", "vlan_id": null},
                "mgmt": {"bridge": "vmbr2", "vlan_id": 1},
                "tech": {"bridge": "vmbr2", "vlan_id": 20}
            },
            "talos": {"nodes": {"talos-01": {"vm_id": 400}}}
        })
    }

    fn create_plan() -> Value {
        json!({"resource_changes": [
            {"address": "module.vms[\"router\"].proxmox_virtual_environment_vm.this",
             "type": "proxmox_virtual_environment_vm", "mode": "managed",
             "change": {"actions": ["create"], "before": null,
               "after": {"node_name": "pve-lab", "vm_id": 100, "protection": true, "started": true,
                 "startup": [{"order": 1}],
                 "disk": [{"datastore_id": "local-lvm", "interface": "scsi0", "size": 32}],
                 "network_device": [
                    {"bridge": "vmbr1", "vlan_id": null},
                    {"bridge": "vmbr2", "vlan_id": 1},
                    {"bridge": "vmbr2", "vlan_id": 20}]}}},
            {"address": "upload", "type": "proxmox_virtual_environment_file", "mode": "managed",
             "change": {"actions": ["create"], "before": null,
               "after": {"node_name": "pve-lab", "datastore_id": "local", "content_type": "import", "overwrite": false}}}
        ]})
    }

    #[test]
    fn refresh_scope_has_only_read_privileges_and_no_root_grant() {
        let req = requirements(&config(), None).unwrap();
        assert!(!req.paths.contains_key("/"));
        let all: BTreeSet<&String> = req.paths.values().flatten().collect();
        let allowed: BTreeSet<&str> = [
            "Sys.Audit", "VM.Audit", "VM.GuestAgent.Audit", "VM.Config.Disk", "Datastore.Audit",
        ]
        .into();
        for p in all {
            assert!(allowed.contains(p.as_str()), "unexpected privilege {p}");
        }
        assert!(req.paths.contains_key("/vms/100"));
        assert!(req.paths.contains_key("/vms/200"));
        assert_eq!(req.storages["local"].iter().map(String::as_str).collect::<Vec<_>>(), ["import"]);
        assert!(req.storages["local-lvm"].contains("images"));
    }

    #[test]
    fn create_plan_grants_scoped_write_privileges() {
        let req = requirements(&config(), Some(&create_plan())).unwrap();
        assert!(req.paths["/"].contains("Sys.Modify"));
        assert!(req.paths["/vms/100"].contains("VM.Allocate"));
        assert!(req.paths["/vms/100"].contains("VM.PowerMgmt"));
        assert!(req.paths["/vms/100"].contains("VM.GuestAgent.Audit"));
        assert!(req.paths["/storage/local"].contains("Datastore.AllocateTemplate"));
        assert!(req.paths["/storage/local-lvm"].contains("Datastore.AllocateSpace"));
        assert!(req.paths.contains_key("/sdn/zones/localnetwork/vmbr1"));
        assert!(req.paths.contains_key("/sdn/zones/localnetwork/vmbr2/1"));
        assert!(req.paths.contains_key("/sdn/zones/localnetwork/vmbr2/20"));
    }

    #[test]
    fn start_only_update_grants_only_power_and_options() {
        let before = json!({"node_name": "pve-lab", "vm_id": 100, "protection": true, "started": false});
        let plan = json!({"resource_changes": [{"address": "router",
            "type": "proxmox_virtual_environment_vm", "mode": "managed",
            "change": {"actions": ["update"], "before": before.clone(),
                "after": {"node_name": "pve-lab", "vm_id": 100, "protection": true, "started": true}}}]});
        let req = requirements(&config(), Some(&plan)).unwrap();
        let write: BTreeSet<&String> = req
            .paths
            .values()
            .flatten()
            .filter(|p| !["Sys.Audit", "VM.Audit", "VM.GuestAgent.Audit", "VM.Config.Disk", "Datastore.Audit"].contains(&p.as_str()))
            .collect();
        let expected: BTreeSet<&str> = ["VM.PowerMgmt", "VM.Config.Options"].into();
        let actual: BTreeSet<&str> = write.iter().map(|s| s.as_str()).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn destroy_and_replacement_are_recorded_with_scoped_rights() {
        let before = json!({"node_name": "pve-lab", "vm_id": 100, "protection": false,
            "disk": [{"interface": "scsi0", "datastore_id": "local-lvm", "size": 32}]});
        for actions in [vec!["delete"], vec!["delete", "create"]] {
            let mut change = json!({"actions": actions, "before": before.clone()});
            if change["actions"] == json!(["delete", "create"]) {
                change["after"] = json!({"node_name": "pve-lab", "vm_id": 100, "protection": false, "disk": []});
            }
            let plan = json!({"resource_changes": [{"address": "router",
                "type": "proxmox_virtual_environment_vm", "mode": "managed", "change": change}]});
            let req = requirements(&config(), Some(&plan)).unwrap();
            assert_eq!(req.destructive, vec!["router".to_string()]);
            assert!(req.paths["/vms/100"].contains("VM.Allocate"));
            assert!(req.paths["/storage/local-lvm"].contains("Datastore.AllocateSpace"));
        }
    }

    #[test]
    fn disk_removal_is_blocked() {
        let old = json!({"node_name": "pve-lab", "vm_id": 100, "protection": true,
            "disk": [{"interface": "scsi0", "size": 32}]});
        let plan = json!({"resource_changes": [{"address": "router",
            "type": "proxmox_virtual_environment_vm", "mode": "managed",
            "change": {"actions": ["update"], "before": old.clone(), "after": {
                "node_name": "pve-lab", "vm_id": 100, "protection": true, "disk": []}}}]});
        let err = requirements(&config(), Some(&plan)).unwrap_err();
        assert!(err.to_string().contains("removal"), "{err}");
    }

    #[test]
    fn disk_flag_update_needs_no_allocation_but_growth_does() {
        let before = json!({"node_name": "pve-lab", "vm_id": 100, "protection": true, "started": false,
            "disk": [{"interface": "scsi0", "datastore_id": "local-lvm", "size": 32, "backup": true}]});
        for (disk, needs_allocation) in [
            (json!({"interface": "scsi0", "datastore_id": "local-lvm", "size": 32, "backup": false}), false),
            (json!({"interface": "scsi0", "datastore_id": "local-lvm", "size": 64, "backup": true}), true),
        ] {
            let plan = json!({"resource_changes": [{"address": "router",
                "type": "proxmox_virtual_environment_vm", "mode": "managed",
                "change": {"actions": ["update"], "before": before.clone(),
                    "after": {"node_name": "pve-lab", "vm_id": 100, "protection": true, "started": false,
                        "disk": [disk]}}}]});
            let req = requirements(&config(), Some(&plan)).unwrap();
            assert_eq!(
                req.paths["/storage/local-lvm"].contains("Datastore.AllocateSpace"),
                needs_allocation
            );
            assert!(!req.paths["/vms/100"].contains("VM.Allocate"));
        }
    }

    #[test]
    fn unknown_vm_field_is_refused() {
        let before = json!({"node_name": "pve-lab", "vm_id": 100, "protection": true});
        let plan = json!({"resource_changes": [{"address": "router",
            "type": "proxmox_virtual_environment_vm", "mode": "managed",
            "change": {"actions": ["update"], "before": before.clone(), "after": {
                "node_name": "pve-lab", "vm_id": 100, "protection": true, "some_future_device": true}}}]});
        let err = requirements(&config(), Some(&plan)).unwrap_err();
        assert!(err.to_string().contains("need a permission audit"), "{err}");
    }

    #[test]
    fn talos_selection_adds_iso_and_node_vm() {
        let mut config = config();
        config["provision"]["talos"] = json!(["talos-01"]);
        let req = requirements(&config, None).unwrap();
        assert!(req.paths.contains_key("/vms/400"));
        assert!(req.storages["local"].contains("iso"));
    }

    #[test]
    fn recovery_password_bootstrap_requires_started_vm() {
        let plan = json!({"resource_changes": [{"address": "terraform_data.recovery_password[\"workstation\"]",
            "type": "terraform_data", "name": "recovery_password", "index": "workstation", "mode": "managed",
            "change": {"actions": ["create"], "before": null, "after": {}}}]});
        let err = requirements(&config(), Some(&plan)).unwrap_err();
        assert!(err.to_string().contains("started NixOS VM"), "{err}");

        let plan = json!({"resource_changes": [{"address": "terraform_data.recovery_password[\"router\"]",
            "type": "terraform_data", "name": "recovery_password", "index": "router", "mode": "managed",
            "change": {"actions": ["create"], "before": null, "after": {}}}]});
        let req = requirements(&config(), Some(&plan)).unwrap();
        assert!(req.paths["/vms/100"].contains("VM.GuestAgent.Unrestricted"));
    }
}
