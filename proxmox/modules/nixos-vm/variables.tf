variable "name" {
  type = string
}

variable "role" { type = string }
variable "guest_network_json" { type = string }

variable "node_name" {
  type = string
}

variable "vm_id" {
  type = number
}

variable "image_path" {
  type = string
}

variable "image_sha256" {
  type = string
}

variable "image_uploaded" {
  description = "The image is already in the import folder of the image datastore."
  type        = bool
  default     = false
}

variable "configuration_json" {
  description = "Resolved nonsecret inputs used to build the image."
  type        = string
}

variable "image_datastore_id" {
  type = string
}

variable "disk_datastore_id" {
  type = string
}

variable "cpu_cores" {
  type = number
}

variable "memory_mib" {
  type = number
}

variable "disk_size_gib" {
  type = number
}

variable "started" {
  type = bool
}

variable "on_boot" {
  type = bool
}

variable "startup_order" {
  type = number
}

variable "data_disk_size_gib" {
  type    = number
  default = 0
}

variable "network_devices" {
  type = list(object({
    mac      = string
    bridge   = string
    vlan_id  = number
    firewall = optional(bool, false)
  }))

  validation {
    condition     = length(var.network_devices) > 0 && length(distinct([for nic in var.network_devices : lower(nic.mac)])) == length(var.network_devices)
    error_message = "VM NIC MACs must be unique and at least one NIC is required."
  }

  validation {
    condition     = alltrue([for nic in var.network_devices : nic.vlan_id == null ? true : (nic.vlan_id >= 1 && nic.vlan_id <= 4094 && floor(nic.vlan_id) == nic.vlan_id)])
    error_message = "Each VLAN must be null (untagged) or an integer from 1 through 4094."
  }
}
