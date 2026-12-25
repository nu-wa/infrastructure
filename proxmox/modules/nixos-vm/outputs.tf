output "vm" {
  value = {
    node    = proxmox_virtual_environment_vm.this.node_name
    vm_id   = proxmox_virtual_environment_vm.this.vm_id
    name    = proxmox_virtual_environment_vm.this.name
    started = proxmox_virtual_environment_vm.this.started
    image   = var.image_uploaded ? "${var.image_datastore_id}:import/${local.image_file}" : proxmox_virtual_environment_file.image[0].id
    sha256  = var.image_sha256
  }
}

output "instance_id" {
  value = proxmox_virtual_environment_vm.this.id
}
