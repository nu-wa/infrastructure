module "vms" {
  source   = "./modules/nixos-vm"
  for_each = var.provision.nixos

  name = var.vms[each.key].name
  role = each.key
  guest_network_json = jsonencode({
    identity = { for key in ["name", "address", "mac", "network"] : key => var.vms[each.key][key] }
    networks = each.key == "router" ? var.networks : { (var.vms[each.key].network) = var.networks[var.vms[each.key].network] }
  })
  configuration_json = each.value.configuration_path == null ? jsonencode(local.configuration) : file(pathexpand(each.value.configuration_path))
  node_name          = var.proxmox.node_name
  vm_id              = var.vms[each.key].vm_id
  image_datastore_id = var.proxmox.image_datastore_id
  disk_datastore_id  = var.proxmox.disk_datastore_id
  cpu_cores          = var.vms[each.key].cpu_cores
  memory_mib         = var.vms[each.key].memory_mib
  disk_size_gib      = var.vms[each.key].disk_size_gib
  startup_order      = var.vms[each.key].startup_order
  image_path         = each.value.image_path
  image_sha256       = each.value.image_sha256
  image_uploaded     = each.value.uploaded
  started            = each.value.started
  on_boot            = each.value.on_boot
  network_devices = each.key == "router" ? [for role in var.router.interface_order : {
    mac      = var.networks[role].mac
    bridge   = var.networks[role].bridge
    vlan_id  = var.networks[role].vlan_id
    firewall = false
    }] : [
    merge(var.networks[var.vms[each.key].network], { mac = var.vms[each.key].mac })
  ]
  data_disk_size_gib = try(var.vms[each.key].data_disk_size_gib, 0)
}

# One copy for all nodes: a second upload of the same file is refused.
resource "proxmox_virtual_environment_file" "talos_iso" {
  count        = length(var.provision.talos) > 0 ? 1 : 0
  node_name    = var.proxmox.node_name
  datastore_id = var.proxmox.iso_datastore_id
  content_type = "iso"
  overwrite    = false

  source_file {
    path      = pathexpand(var.talos.iso_path)
    file_name = "talos-${var.talos.version}-${var.talos.iso_sha256}.iso"
    checksum  = var.talos.iso_sha256
  }

  lifecycle {
    precondition {
      condition     = try(filesha256(pathexpand(var.talos.iso_path)), "") == var.talos.iso_sha256
      error_message = "Download the reviewed Talos ISO with the QEMU guest agent extension and supply its SHA-256."
    }
  }
}

module "talos" {
  source   = "./modules/talos-vm"
  for_each = toset(var.provision.talos)

  node              = var.talos.nodes[each.key]
  node_name         = var.proxmox.node_name
  disk_datastore_id = var.proxmox.disk_datastore_id
  iso_id            = one(proxmox_virtual_environment_file.talos_iso[*].id)
  talos_version     = var.talos.version
  installer_image   = var.talos.installer_image
  network           = var.networks.k8s
}
