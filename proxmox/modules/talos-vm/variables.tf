variable "node" {
  type = object({
    name             = string
    vm_id            = number
    address          = string
    mac              = string
    cpu_cores        = number
    memory_mib       = number
    disk_size_gib    = number
    direct_disk_path = string
    # A virtual second disk, for hosts without a disk to pass through (the lab).
    data_disk_size_gib = optional(number, 0)
    started            = optional(bool, false)
    on_boot            = optional(bool, true)
  })
}

variable "node_name" { type = string }
variable "disk_datastore_id" { type = string }
variable "iso_id" { type = string }
variable "talos_version" { type = string }
variable "installer_image" { type = string }
variable "network" { type = object({ bridge = string, vlan_id = number }) }
