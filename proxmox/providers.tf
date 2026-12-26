provider "proxmox" {
  # `infra --admin` reaches the API by another name than the recovery path does.
  endpoint = coalesce(var.api_endpoint, var.proxmox.endpoint)
}

variable "api_endpoint" {
  description = "Set by `infra --admin`; otherwise proxmox.endpoint is used."
  type        = string
  default     = null
}
