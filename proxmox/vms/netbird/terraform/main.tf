terraform {
  required_version = ">= 1.11.0"
  required_providers {
    netbird = { source = "netbirdio/netbird", version = "0.0.11" }
  }
}

locals {
  config    = jsondecode(file("${path.module}/../../../generated/configuration.json"))
  netbird   = local.config.netbird
  resources = local.netbird.router_peer_id == null ? {} : local.netbird.resources
  apps      = try(local.config.apps, null)
  # Names only the router's DNS knows. Everything else keeps using the device's own DNS.
  private_domains = concat([local.config.public_domain], local.apps == null ? [] : concat(
    [for label in concat(local.apps.names, keys(try(local.apps.services, {}))) : "${label}.${local.apps.domain}"],
    try(local.apps.admin_hosts, []),
  ))
  groups = toset(flatten([for resource in values(local.resources) : resource.groups]))
}

variable "oidc_client_secret" {
  type        = string
  sensitive   = true
  description = "Supply through TF_VAR_oidc_client_secret; must match Authentik's runtime NETBIRD_OIDC_CLIENT_SECRET."
}

provider "netbird" {
  management_url = "https://${local.netbird.hostname}"
}

resource "netbird_identity_provider" "authentik" {
  name          = "Authentik"
  type          = "oidc"
  issuer        = "https://${local.config.authentik.public_hostname}/application/o/${local.netbird.slug}/"
  client_id     = local.netbird.client_id
  client_secret = var.oidc_client_secret
}

resource "netbird_account_settings" "identity" {
  network_range                 = local.netbird.overlay_cidr
  jwt_groups_enabled            = true
  jwt_groups_claim_name         = "groups"
  jwt_allow_groups              = values(local.config.identity.groups)
  groups_propagation_enabled    = true
  peer_login_expiration_enabled = true
  peer_login_expiration         = local.netbird.peer_login_expiration
  regular_users_view_blocked    = true
  peer_approval_enabled         = false
  peer_expose_enabled           = false
  network_traffic_logs_enabled  = false
}

resource "netbird_policy" "default" {
  for_each = local.netbird.default_policy_id == null ? {} : { default = local.netbird.default_policy_id }
  name     = "Default"
  enabled  = false
}

import {
  for_each = local.netbird.default_policy_id == null ? {} : { default = local.netbird.default_policy_id }
  to       = netbird_policy.default[each.key]
  id       = each.value
}

data "netbird_group" "identity" {
  for_each = local.groups
  name     = each.value
  lifecycle {
    postcondition {
      condition     = self.issued == "jwt"
      error_message = "Access groups must come from verified OIDC claims, not manually populated groups."
    }
  }
}

resource "netbird_nameserver_group" "private" {
  count                  = local.netbird.router_peer_id == null ? 0 : 1
  name                   = "Private names"
  description            = "Answers for private sites and VMs, from the router."
  nameservers            = [{ ip = split("/", local.config.networks.mgmt.address)[0], ns_type = "udp", port = 53 }]
  domains                = local.private_domains
  groups                 = [for group in data.netbird_group.identity : group.id]
  primary                = false
  search_domains_enabled = false
  enabled                = true
}

resource "netbird_network" "infrastructure" {
  name = "Infrastructure"
}

resource "netbird_group" "destination" {
  for_each = local.resources
  name     = "resource-${each.key}"
}

resource "netbird_network_resource" "destination" {
  for_each   = local.resources
  network_id = netbird_network.infrastructure.id
  name       = each.key
  address    = each.value.address
  groups     = [netbird_group.destination[each.key].id]
  enabled    = true
}

resource "netbird_policy" "access" {
  for_each = local.resources
  name     = "access-${each.key}"
  enabled  = true
  rule {
    name          = each.key
    action        = "accept"
    enabled       = true
    bidirectional = false
    protocol      = each.value.protocol
    ports         = [for port in each.value.ports : tostring(port)]
    sources       = [for group in each.value.groups : data.netbird_group.identity[group].id]
    destinations  = [netbird_group.destination[each.key].id]
  }
}

resource "netbird_network_router" "router" {
  count      = local.netbird.router_peer_id == null ? 0 : 1
  network_id = netbird_network.infrastructure.id
  peer       = local.netbird.router_peer_id
  masquerade = true
  metric     = 100
  enabled    = true
  depends_on = [netbird_policy.default, netbird_policy.access]
  lifecycle {
    precondition {
      condition     = local.netbird.default_policy_id != null
      error_message = "Import and disable the initial allow-all policy before enabling routed access."
    }
  }
}
