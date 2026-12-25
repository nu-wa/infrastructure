locals {
  image_path          = pathexpand(var.image_path)
  image_file          = "nixos-${var.name}-${var.image_sha256}.qcow2"
  image_configuration = try(jsondecode(file("${dirname(pathexpand(var.image_path))}/configuration.json")), null)
}

moved {
  from = proxmox_virtual_environment_file.image
  to   = proxmox_virtual_environment_file.image[0]
}

# Not needed when `infra prod upload` already put the image there, compressed on the way.
resource "proxmox_virtual_environment_file" "image" {
  count        = var.image_uploaded ? 0 : 1
  node_name    = var.node_name
  datastore_id = var.image_datastore_id
  content_type = "import"
  overwrite    = false

  source_file {
    path      = local.image_path
    file_name = local.image_file
    checksum  = var.image_sha256
  }

  # The upload is keyed by its image checksum. A new image is a new file, and new VMs
  # use it. Existing guests keep their disk and are updated with nixos-rebuild.
  lifecycle {
    ignore_changes = [source_file]

    precondition {
      condition     = try(filesha256(local.image_path), "") == var.image_sha256
      error_message = "Build the QCOW2 locally and supply its actual reviewed SHA-256."
    }
  }
}

resource "proxmox_virtual_environment_vm" "this" {
  node_name   = var.node_name
  vm_id       = var.vm_id
  name        = var.name
  description = "NixOS ${var.name}; source image SHA-256 ${var.image_sha256}"
  tags        = ["managed-by-opentofu", "nixos", var.name]

  bios          = "ovmf"
  machine       = "q35"
  scsi_hardware = "virtio-scsi-pci"
  boot_order    = ["scsi0"]

  started    = var.started
  on_boot    = var.on_boot
  protection = false

  startup {
    order = var.startup_order
  }

  cpu {
    cores = var.cpu_cores
    type  = "host"
  }

  memory {
    dedicated = var.memory_mib
    floating  = 0
  }

  agent {
    enabled = true
  }

  # Serial console for `qm terminal <vmid>` from the Proxmox host. It works when the guest's
  # network is down, which is the case this exists for (see roadmap: router-down recovery).
  serial_device {
    device = "socket"
  }

  operating_system {
    type = "l26"
  }

  efi_disk {
    datastore_id      = var.disk_datastore_id
    file_format       = "raw"
    type              = "4m"
    pre_enrolled_keys = false
  }

  disk {
    datastore_id = var.disk_datastore_id
    import_from  = var.image_uploaded ? "${var.image_datastore_id}:import/${local.image_file}" : proxmox_virtual_environment_file.image[0].id
    interface    = "scsi0"
    file_format  = "raw"
    size         = var.disk_size_gib
    ssd          = true
    discard      = "on"
  }

  dynamic "disk" {
    iterator = data_disk
    for_each = var.data_disk_size_gib > 0 ? [var.data_disk_size_gib] : []
    content {
      datastore_id = var.disk_datastore_id
      interface    = "scsi1"
      file_format  = "raw"
      size         = data_disk.value
      ssd          = true
      discard      = "on"
      backup       = true
    }
  }

  dynamic "network_device" {
    for_each = var.network_devices
    content {
      model       = "virtio"
      bridge      = network_device.value.bridge
      mac_address = upper(network_device.value.mac)
      vlan_id     = network_device.value.vlan_id
      firewall    = network_device.value.firewall
      mtu         = 1500
    }
  }

  lifecycle {
    ignore_changes = [disk[0].import_from]
  }
}
