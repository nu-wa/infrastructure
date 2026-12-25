output "vms" {
  description = "Provisioned NixOS VM identities; the default provisions none."
  value       = { for role, vm in module.vms : role => vm.vm }
}

output "talos_vms" {
  description = "Provisioned Talos VM identities."
  value       = { for role, vm in module.talos : role => vm.vm }
}
