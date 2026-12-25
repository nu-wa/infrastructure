resource "proxmox_virtual_environment_vm" "this" {
  node_name   = var.node_name
  vm_id       = var.node.vm_id
  name        = var.node.name
  description = "Talos ${var.talos_version}; installer ${var.installer_image}; attach ${var.node.direct_disk_path} manually at scsi1"
  tags        = ["managed-by-opentofu", "talos", "kubernetes"]

  bios          = "ovmf"
  machine       = "q35"
  scsi_hardware = "virtio-scsi-pci"
  boot_order    = ["scsi0", "ide3"]
  started       = var.node.started
  on_boot       = var.node.on_boot
  protection    = true

  startup {
    order = 5
  }
  cpu {
    cores = var.node.cpu_cores
    type  = "host"
  }
  memory {
    dedicated = var.node.memory_mib
    floating  = 0
  }
  agent {
    enabled = true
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
    interface    = "scsi0"
    file_format  = "raw"
    size         = var.node.disk_size_gib
    cache        = "none"
    ssd          = true
    discard      = "on"
  }

  dynamic "disk" {
    for_each = var.node.data_disk_size_gib > 0 ? [var.node.data_disk_size_gib] : []
    content {
      datastore_id = var.disk_datastore_id
      interface    = "scsi1"
      file_format  = "raw"
      size         = disk.value
      discard      = "on"
    }
  }

  cdrom {
    file_id = var.iso_id
  }

  network_device {
    model       = "virtio"
    bridge      = var.network.bridge
    vlan_id     = var.network.vlan_id
    mac_address = upper(var.node.mac)
    mtu         = 1500
  }

  serial_device {
    device = "socket"
  }

  # A real screen: Talos draws its console there, and F3 on it sets the first address.
  vga {
    type = "std"
  }

  lifecycle {
    prevent_destroy = true
    # scsi1 and the first start are done by hand: never touch the disks or stop the node again.
    ignore_changes = [disk, started]
  }
}

output "vm" {
  value = {
    name    = proxmox_virtual_environment_vm.this.name
    vm_id   = proxmox_virtual_environment_vm.this.vm_id
    address = var.node.address
    iso     = var.iso_id
  }
}
