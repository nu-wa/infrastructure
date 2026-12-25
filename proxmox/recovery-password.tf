resource "terraform_data" "recovery_password" {
  for_each = { for role, guest in var.provision.nixos : role => guest if guest.started }

  triggers_replace = {
    instance_id = module.vms[each.key].instance_id
    vm_id       = module.vms[each.key].vm.vm_id
    name        = module.vms[each.key].vm.name
    node        = var.proxmox.node_name
    endpoint    = var.proxmox.endpoint
    source      = abspath(pathexpand(var.bootstrap_password_hash_file))
    fingerprint = filesha256(pathexpand(var.bootstrap_password_hash_file))
    destination = var.access.bootstrap_password_hash_files[each.key]
    script      = filesha256("${path.module}/../tools/infra/target/release/infra")
    local_tls   = var.lab.local_tls_enabled
  }

  # Wait for creation/start, even though VM IDs and names are known at plan time.
  depends_on = [module.vms]

  provisioner "local-exec" {
    command = "../tools/infra/target/release/infra bootstrap-password --guest"
    environment = {
      INFRA_BOOTSTRAP_GUEST = jsonencode(merge(self.triggers_replace, { role = each.key }))
    }
  }
}
