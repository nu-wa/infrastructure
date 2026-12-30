# Input contract for the Proxmox deployment. Only nonsecret values belong here;
# secrets are referenced by runtime file path. This file was reconstructed from
# the *.tfvars.example files (no original copy exists), so keep its validations
# under review when changing them.


variable "public_domain" {
  description = "Application/proxy DNS suffix. Public DNS records are managed separately."
  type        = string
  validation {
    condition = (
      length(var.public_domain) <= 253 && can(regex("^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.public_domain))
    )
    error_message = "public_domain must be a valid DNS suffix without a trailing dot."
  }
}

variable "internal_domain" {
  description = "Private VM DNS suffix served by Blocky; never used for Caddy application routes or public DNS publication."
  type        = string
  validation {
    condition = (
      length(var.internal_domain) <= 253 && can(regex("^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.internal_domain)) &&
      var.internal_domain != var.public_domain &&
      !endswith(var.public_domain, ".${var.internal_domain}")
    )
    error_message = "internal_domain must be a valid private DNS suffix, distinct from and not a parent of public_domain."
  }
}

variable "dns" {
  description = "Router Blocky settings: DoH upstreams with bootstrap resolvers, metrics, and query-log privacy."
  type = object({
    upstreams           = list(string)
    bootstrap_upstreams = list(string)
    metrics_port        = number
    log_privacy         = bool
    metrics_sources     = list(string)
  })
  validation {
    condition = (
      alltrue([for u in concat(var.dns.upstreams, var.dns.bootstrap_upstreams) : can(regex("^(https://|[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+)", u))]) &&
      var.dns.metrics_port >= 1 && var.dns.metrics_port <= 65535 && floor(var.dns.metrics_port) == var.dns.metrics_port &&
      alltrue([for s in var.dns.metrics_sources : can(cidrhost(s, 0))])
    )
    error_message = "Use DoH or IP upstreams, a valid metrics port, and CIDR metrics sources."
  }
}

variable "timezone" {
  description = "Guest time zone."
  type        = string
  validation {
    condition     = can(regex("^[A-Za-z_]+(/[A-Za-z_+-]+)*$", var.timezone))
    error_message = "timezone must be an IANA time zone name."
  }
}

variable "lab" {
  description = "Local lab TLS trust settings; disabled outside the lab."
  type = object({
    local_tls_enabled          = optional(bool, false)
    tls_ca_certificate         = optional(string)
    tls_ca_trusted_nixos_roles = optional(list(string), [])
  })
  default = {}
}

variable "configuration_export_only" {
  description = "Permit incomplete Talos hardware inputs while exporting shared configuration; normal plans keep strict validation."
  type        = bool
  default     = false
}

variable "bootstrap_password_hash_file" {
  description = "Local SHA-512 recovery password hash file, delivered by the OpenTofu recovery_password resources. Only its path and fingerprint enter state; never exported to Nix."
  type        = string
  default     = null
  validation {
    condition = var.configuration_export_only || (
      alltrue([for guest in values(var.provision.nixos) : !guest.started]) ||
      try(fileexists(pathexpand(var.bootstrap_password_hash_file)), false)
    )
    error_message = "Started NixOS guests require bootstrap_password_hash_file pointing to a local recovery hash file."
  }
}

variable "proxmox" {
  description = "Existing Proxmox host, bridges/storage prerequisites, and API URL. The provisioning runner supplies a temporary API token."
  type = object({
    endpoint            = string
    gui_url             = optional(string)
    node_name           = string
    management_address  = string
    ssh_port            = number
    access_broker_user  = optional(string, "infra-access")
    bootstrap_jump_user = optional(string, "infra-jump")
    image_datastore_id  = string
    iso_datastore_id    = string
    disk_datastore_id   = string
  })
  validation {
    condition = (
      can(regex("^https://[^/@?#]+/$", var.proxmox.endpoint)) && (
        var.proxmox.ssh_port >= 1 && var.proxmox.ssh_port <= 65535 && floor(var.proxmox.ssh_port) == var.proxmox.ssh_port
      ) && try(cidrcontains(var.networks.mgmt.cidr, var.proxmox.management_address), false) &&
      (var.proxmox.gui_url == null ? true : can(regex("^https://[^/@?#]+/?$", var.proxmox.gui_url))) &&
      can(regex("^[a-z_][a-z0-9_-]{0,30}$", var.proxmox.access_broker_user)) &&
      can(regex("^[a-z_][a-z0-9_-]{0,30}$", var.proxmox.bootstrap_jump_user)) &&
      var.proxmox.access_broker_user != var.proxmox.bootstrap_jump_user &&
      alltrue([for user in [var.proxmox.access_broker_user, var.proxmox.bootstrap_jump_user] :
      !contains(["root", "nobody", var.access.bootstrap_username, var.access.username], user)])
    )
    error_message = "Use an HTTPS API URL without credentials, a valid SSH port, a Proxmox management address, and distinct non-root broker/jump usernames."
  }
}

variable "host" {
  description = "Manual Proxmox host configuration and independent recovery VPN. No host resources are applied by OpenTofu."
  type = object({
    public_address              = string
    additional_public_addresses = map(string)
    public_gateway              = string
    public_bridge               = string
    public_nic                  = string
    internal_nic                = optional(string)
    gui_port                    = number
    public_ssh_sources          = list(string)
    public_gui_sources          = list(string)
    dns_resolvers               = list(string)
    recovery_wireguard = object({
      interface        = string
      address          = string
      cidr             = string
      port             = number
      private_key_file = string
      peers = list(object({
        address    = string
        public_key = string
      }))
    })
  })
  validation {
    condition = (
      can(cidrhost(var.host.public_address, 0)) &&
      alltrue([for addr in values(var.host.additional_public_addresses) : can(cidrhost(addr, 0))]) &&
      can(regex("^[a-z0-9_.-]+$", var.host.public_bridge)) &&
      can(regex("^[a-z0-9_.-]+$", var.host.public_nic)) &&
      (var.host.internal_nic == null ? true : can(regex("^[a-z0-9_.-]+$", var.host.internal_nic))) &&
      var.host.gui_port >= 1 && var.host.gui_port <= 65535 && floor(var.host.gui_port) == var.host.gui_port &&
      alltrue([for s in concat(var.host.public_ssh_sources, var.host.public_gui_sources) : can(cidrhost(s, 0))]) &&
      alltrue([for r in var.host.dns_resolvers : can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", r))]) &&
      can(regex("^[a-z0-9-]+$", var.host.recovery_wireguard.interface)) &&
      can(cidrhost(var.host.recovery_wireguard.address, 0)) && can(cidrhost(var.host.recovery_wireguard.cidr, 0)) &&
      var.host.recovery_wireguard.port >= 1 && var.host.recovery_wireguard.port <= 65535 &&
      startswith(var.host.recovery_wireguard.private_key_file, "/etc/wireguard/") && can(regex("^/[A-Za-z0-9_./-]+$", var.host.recovery_wireguard.private_key_file)) && !strcontains(var.host.recovery_wireguard.private_key_file, "..") &&
      length(var.host.recovery_wireguard.peers) > 0 &&
      alltrue([for peer in var.host.recovery_wireguard.peers :
      can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", peer.address)) && can(regex("^[A-Za-z0-9+/]{43}=$", peer.public_key))])
    )
    error_message = "Use CIDR public addresses, interface names, a valid GUI port, CIDR source allowlists, IP resolvers, and a well-formed recovery WireGuard stanza."
  }
}

variable "networks" {
  description = "Stable implementation roles for bridges/VLANs; nicknames, addresses, and VM attachments are configurable."
  type = map(object({
    mac      = string
    address  = string
    cidr     = string
    bridge   = string
    vlan_id  = optional(number)
    nickname = string
  }))
  validation {
    condition = (
      contains(keys(var.networks), "wan") && contains(keys(var.networks), "mgmt") &&
      alltrue([for name, nic in var.networks :
        can(cidrhost(nic.address, 0)) && can(cidrhost(nic.cidr, 0)) && can(regex("^([0-9a-f]{2}:){5}[0-9a-f]{2}$", nic.mac)) &&
        can(regex("^[a-z0-9_.-]+$", nic.bridge)) && can(regex("^[a-z0-9-]+$", nic.nickname)) &&
        (nic.vlan_id == null ? true : (nic.vlan_id >= 1 && nic.vlan_id <= 4094 && floor(nic.vlan_id) == nic.vlan_id))
      ]) &&
      length(distinct([for nic in values(var.networks) : nic.cidr])) == length(var.networks) &&
      length(distinct([for nic in values(var.networks) : lower(nic.mac)])) == length(var.networks)
    )
    error_message = "Declare non-overlapping wan/mgmt networks with unique CIDRs and MACs, valid bridges, and VLANs 1-4094 or null."
  }
  validation {
    # Untagged is VLAN 1 on the bridge. Two router cards in one VLAN answer for each other's address.
    condition     = length(distinct([for nic in values(var.networks) : "${nic.bridge}/${coalesce(nic.vlan_id, 1)}"])) == length(var.networks)
    error_message = "Two networks share a bridge and VLAN (no vlan_id means VLAN 1): give each its own."
  }
}

variable "vms" {
  description = "Declared NixOS guest roles. router has no single network; every other role attaches to one network role."
  type = map(object({
    name               = string
    vm_id              = number
    cpu_cores          = number
    memory_mib         = number
    disk_size_gib      = number
    startup_order      = number
    network            = optional(string)
    address            = optional(string)
    mac                = optional(string)
    data_disk_size_gib = optional(number, 0)
  }))
  validation {
    condition = (
      contains(keys(var.vms), "router") && contains(keys(var.vms), "workstation") &&
      alltrue([for role, vm in var.vms : vm.vm_id >= 100 && floor(vm.vm_id) == vm.vm_id &&
      vm.cpu_cores >= 1 && vm.memory_mib >= 128 && vm.disk_size_gib >= 8 && vm.data_disk_size_gib >= 0]) &&
      length(distinct([for vm in values(var.vms) : vm.vm_id])) == length(var.vms) &&
      length(distinct([for vm in values(var.vms) : lower(vm.mac) if vm.mac != null])) == length([for vm in values(var.vms) : vm.mac if vm.mac != null]) &&
      alltrue([for role, vm in var.vms : role == "router" ? (vm.network == null && vm.address == null && vm.mac == null)
        : (vm.network != null && contains(keys(var.networks), vm.network) && vm.address != null && can(cidrhost(vm.address, 0)) &&
          try(cidrcontains(var.networks[vm.network].cidr, cidrhost(vm.address, 0)), false) && vm.mac != null &&
      can(regex("^([0-9a-f]{2}:){5}[0-9a-f]{2}$", vm.mac)))])
    )
    error_message = "router is multi-homed; every other VM needs a declared network, an in-subnet CIDR address, and a unique MAC."
  }
}

variable "router" {
  description = "NixOS router settings: interface order, transit gateway, public ingress aliases, admin sources, BGP exports, and DNAT forwards."
  type = object({
    interface_order           = list(string)
    upstream_gateway          = string
    public_ingress_addresses  = map(string)
    bootstrap_admin_addresses = list(string)
    bgp_export_prefixes       = optional(list(string))
    public_forwards = list(object({
      public_ip        = string
      protocol         = string
      port             = number
      destination      = string
      destination_port = optional(number)
    }))
  })
  validation {
    condition = (
      alltrue([for role in var.router.interface_order : contains(keys(var.networks), role)]) &&
      length(distinct(var.router.interface_order)) == length(var.router.interface_order) &&
      can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", var.router.upstream_gateway)) &&
      can(cidrhost(var.networks.wan.address, 0)) && try(cidrcontains(var.networks.wan.cidr, "${var.router.upstream_gateway}/32"), false) &&
      alltrue([for addr in values(var.router.public_ingress_addresses) : can(cidrhost(addr, 0)) && try(cidrcontains(var.networks.wan.cidr, cidrhost(addr, 0)), false)]) &&
      alltrue([for a in var.router.bootstrap_admin_addresses : can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", a))]) &&
      (var.router.bgp_export_prefixes == null ? true : alltrue([for p in var.router.bgp_export_prefixes : can(cidrhost(p, 32))])) &&
      alltrue([for f in var.router.public_forwards :
        contains(keys(var.router.public_ingress_addresses), f.public_ip) &&
        contains(["tcp", "udp"], f.protocol) && f.port >= 1 && f.port <= 65535 &&
        can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", f.destination)) &&
        (f.destination_port == null ? true : (f.destination_port >= 1 && f.destination_port <= 65535))
      ])
    )
    error_message = "Router interfaces must be declared networks; ingress aliases and the upstream gateway live in the WAN transit; forwards need a known public role, tcp/udp, and valid ports."
  }
}

variable "database" {
  description = "The shared PostgreSQL VM. offsite_repository is a restic repository for its nightly dumps, or null for local copies only."
  type = object({
    offsite_repository = optional(string)
    # A database for the mail server, with its password in secrets/vms/database-stalwart.sops.yaml.
    stalwart = optional(bool, false)
  })
  default = {}
  validation {
    condition     = var.database.offsite_repository == null || can(regex("^sftp:[a-z0-9-]+@[a-z0-9.-]+:[A-Za-z0-9_./-]+$", var.database.offsite_repository))
    error_message = "Use an sftp:user@host:directory repository without a password in it."
  }
}

variable "nightshift" {
  description = "The Nightshift app in the cluster, or null without it: a database, and a login with Authentik. `infra nightshift-secret` makes its passwords."
  type        = object({ hostname = string })
  default     = null
  validation {
    condition     = var.nightshift == null ? true : can(regex("^([a-z0-9-]+\\.)+[a-z]+$", var.nightshift.hostname))
    error_message = "nightshift.hostname must be a DNS name."
  }
}

variable "mailarr" {
  description = "The Mailarr app in the cluster, or null without it: its two databases, and a login with Authentik. `infra mailarr-secret` makes its passwords."
  type        = object({ hostname = string })
  default     = null
  validation {
    condition     = var.mailarr == null ? true : can(regex("^([a-z0-9-]+\\.)+[a-z]+$", var.mailarr.hostname))
    error_message = "mailarr.hostname must be a DNS name."
  }
}

variable "penpot" {
  description = "The Penpot design tool in the cluster, or null without it: its database, and a login with Authentik. `infra penpot-secret` makes its passwords."
  type        = object({ hostname = string })
  default     = null
  validation {
    condition     = var.penpot == null ? true : can(regex("^([a-z0-9-]+\\.)+[a-z]+$", var.penpot.hostname))
    error_message = "penpot.hostname must be a DNS name."
  }
}

variable "authentik" {
  description = "Authentik software and restore gate; these are nonsecret settings for the standalone VM."
  type = object({
    public_hostname               = string
    image                         = string
    service_uid                   = number
    service_gid                   = number
    http_port                     = number
    server_metrics_port           = number
    worker_metrics_port           = number
    ldap_port                     = number
    ldap_metrics_port             = number
    restore_approval_file         = string
    ldap_outpost_environment_file = string
    # Outgoing mail, for invitations. The password is authentik_smtp_password in the guest's SOPS file.
    email = optional(object({ host = string, port = number, username = string, from = string }))
  })
  validation {
    condition = (
      can(regex("^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.authentik.public_hostname)) &&
      startswith(var.authentik.image, "ghcr.io/goauthentik/server:") &&
      alltrue([for p in [var.authentik.http_port, var.authentik.server_metrics_port, var.authentik.worker_metrics_port, var.authentik.ldap_port, var.authentik.ldap_metrics_port] :
      p >= 1 && p <= 65535 && floor(p) == p]) &&
      startswith(var.authentik.restore_approval_file, "/var/lib/") && !strcontains(var.authentik.restore_approval_file, "..") &&
      startswith(var.authentik.ldap_outpost_environment_file, "/var/lib/") && !strcontains(var.authentik.ldap_outpost_environment_file, "..")
    )
    error_message = "Use a valid public hostname, a pinned Authentik image, valid ports, and /var/lib runtime paths."
  }
}

variable "harbor" {
  description = "Harbor Compose settings. Credentials stay in runtime environment files outside Terraform and Nix."
  type = object({
    hostname          = string
    version           = string
    redis_image       = string
    bind_address      = string
    http_port         = number
    compose_directory = string
    data_directory    = string
    redis_directory   = string
    log_directory     = string
    network_name      = string
    job_workers       = number
  })
  validation {
    condition = (
      can(regex("^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.harbor.hostname)) &&
      can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", var.harbor.bind_address)) &&
      try(cidrcontains(var.networks.tech.cidr, "${var.harbor.bind_address}/32"), false) &&
      var.harbor.http_port >= 1 && var.harbor.http_port <= 65535 &&
      var.harbor.job_workers >= 1 &&
      alltrue([for directory in [var.harbor.compose_directory, var.harbor.data_directory, var.harbor.redis_directory, var.harbor.log_directory] : startswith(directory, "/") && !strcontains(directory, "..") && can(regex("^/[A-Za-z0-9_./-]+$", directory))])
    )
    error_message = "Harbor needs a valid hostname, an address on the technical network, valid ports, and absolute data directories."
  }
}

variable "forgejo" {
  description = "Forgejo deployment inputs; passwords remain in the runtime environment file."
  type = object({
    image             = string
    bind_address      = string
    http_port         = number
    ssh_port          = number
    compose_directory = string
    data_directory    = string
    environment_file  = string
    # Who may sign in with Authentik; names from identity.groups. Empty leaves only its own accounts.
    login_groups = optional(list(string), [])
  })
  validation {
    condition = (
      alltrue([for group in var.forgejo.login_groups : contains(keys(var.identity.groups), group)]) &&
      can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", var.forgejo.bind_address)) &&
      try(cidrcontains(var.networks.tech.cidr, "${var.forgejo.bind_address}/32"), false) &&
      var.forgejo.http_port >= 1 && var.forgejo.http_port <= 65535 &&
      var.forgejo.ssh_port >= 1 && var.forgejo.ssh_port <= 65535 &&
      alltrue([for path in [var.forgejo.compose_directory, var.forgejo.data_directory, var.forgejo.environment_file] : startswith(path, "/") && !strcontains(path, "..") && can(regex("^/[A-Za-z0-9_./-]+$", path))])
    )
    error_message = "Forgejo binds to the technical network; ports must be valid, login groups known, and all paths absolute without traversal."
  }
}

variable "garage" {
  description = "Garage container, config, and preserved object-data directory."
  type = object({
    image             = string
    compose_directory = string
    config_file       = string
    data_directory    = string
    s3_port           = number
    web_port          = number
  })
  validation {
    condition = (
      var.garage.s3_port >= 1 && var.garage.s3_port <= 65535 && var.garage.web_port >= 1 && var.garage.web_port <= 65535 &&
      var.garage.s3_port != var.garage.web_port &&
      alltrue([for path in [var.garage.compose_directory, var.garage.config_file, var.garage.data_directory] : startswith(path, "/") && !strcontains(path, "..") && can(regex("^/[A-Za-z0-9_./-]+$", path))])
    )
    error_message = "Garage needs distinct valid ports and absolute paths without traversal."
  }
}

variable "runner" {
  description = "Forgejo Actions runner deployment inputs. The Docker socket grants jobs control of the runner VM."
  type = object({
    image                 = string
    compose_directory     = string
    config_file           = string
    data_directory        = string
    cache_directory       = string
    docker_auth_directory = string
    environment_file      = string
  })
  validation {
    condition     = alltrue([for path in [var.runner.compose_directory, var.runner.config_file, var.runner.data_directory, var.runner.cache_directory, var.runner.docker_auth_directory, var.runner.environment_file] : startswith(path, "/") && !strcontains(path, "..") && can(regex("^/[A-Za-z0-9_./-]+$", path))])
    error_message = "Runner paths must be absolute and free of traversal."
  }
}

variable "nfs" {
  description = "NFS/media export settings. The media export is currently empty; consumers are mapped before recreation."
  type = object({
    data_label     = string
    data_directory = string
    client_cidrs   = list(string)
    export_rules   = list(string)
  })
  validation {
    condition = (
      startswith(var.nfs.data_directory, "/srv/") && !strcontains(var.nfs.data_directory, "..") &&
      alltrue([for cidr in var.nfs.client_cidrs : can(cidrhost(cidr, 0))]) &&
      alltrue([for rule in var.nfs.export_rules : can(regex("^/\\S+ \\S+\\(\\S+\\)$", rule))])
    )
    error_message = "NFS data lives under /srv, clients are CIDRs, and export rules are '<path> <cidr>(<options>)'."
  }
}

variable "access" {
  description = "Linux identities, public SSH keys, and runtime credential-file paths. No passwords or private keys."
  type = object({
    username                      = string
    bootstrap_username            = string
    ssh_prefix                    = optional(string)
    admin_authorized_keys         = list(string)
    recovery_authorized_keys      = map(list(string))
    bootstrap_password_hash_files = map(string)
    sudo_timeout_minutes          = number
    ssh_ca_public_keys            = optional(list(string), [])
    ldap = object({
      enabled_vms             = list(string)
      port                    = number
      base_dn                 = string
      bind_dn                 = string
      login_group             = string
      sudo_group              = string
      login_groups            = map(list(string))
      sudo_groups             = map(list(string))
      environment_files       = map(string)
      provider_name           = string
      outpost_name            = string
      ca_certificate_file     = optional(string)
      offline_expiration_days = number
    })
  })
  validation {
    condition = (
      length(var.access.admin_authorized_keys) > 0 &&
      alltrue([for role in keys(var.vms) : try(length(var.access.recovery_authorized_keys[role]) > 0, false)]) &&
      alltrue([for key in concat(var.access.admin_authorized_keys, flatten(values(var.access.recovery_authorized_keys)), var.access.ssh_ca_public_keys) :
        can(regex("^(ssh-ed25519|ssh-rsa|ecdsa-sha2-[^ ]+|sk-ssh-ed25519@openssh.com) [A-Za-z0-9+/=]+( [^\\r\\n]*)?$", key))
      ])
    )
    error_message = "Supply public administrative keys and nonempty recovery keys for every declared VM; keys must be single-line OpenSSH public keys."
  }
  validation {
    condition = (
      alltrue([for name in [var.access.username, var.access.bootstrap_username] : can(regex("^[a-z_][a-z0-9_-]*$", name)) && !contains(["root", "authentik", "postgres", "nobody"], name)]) &&
      var.access.username != var.access.bootstrap_username &&
      var.access.sudo_timeout_minutes >= 0 && var.access.sudo_timeout_minutes <= 15 && floor(var.access.sudo_timeout_minutes) == var.access.sudo_timeout_minutes &&
      var.access.ldap.offline_expiration_days >= 0 && floor(var.access.ldap.offline_expiration_days) == var.access.ldap.offline_expiration_days &&
      var.access.ldap.port >= 1 && var.access.ldap.port <= 65535 &&
      can(regex("^[a-zA-Z0-9_.-]+$", var.access.ldap.login_group)) &&
      can(regex("^[a-zA-Z0-9_.-]+$", var.access.ldap.sudo_group)) &&
      alltrue([for name in [var.access.ldap.provider_name, var.access.ldap.outpost_name] : name != "" && !strcontains(name, "\n")]) &&
      alltrue([for value in [var.access.ldap.base_dn, var.access.ldap.bind_dn] : value != "" && !strcontains(value, "\n") && !strcontains(value, "\r")]) &&
      can(regex("^cn=[a-zA-Z0-9_.-]+,ou=users,", var.access.ldap.bind_dn)) && endswith(var.access.ldap.bind_dn, var.access.ldap.base_dn) &&
      alltrue([for role in var.access.ldap.enabled_vms : contains(keys(var.vms), role) && contains(keys(var.access.ldap.environment_files), role)]) &&
      length(distinct(var.access.ldap.enabled_vms)) == length(var.access.ldap.enabled_vms) &&
      toset(keys(var.access.ldap.login_groups)) == toset(var.access.ldap.enabled_vms) &&
      toset(keys(var.access.ldap.sudo_groups)) == toset(var.access.ldap.enabled_vms) &&
      alltrue([for role in var.access.ldap.enabled_vms :
        length(var.access.ldap.login_groups[role]) > 0 &&
        length(distinct(var.access.ldap.login_groups[role])) == length(var.access.ldap.login_groups[role]) &&
        length(distinct(var.access.ldap.sudo_groups[role])) == length(var.access.ldap.sudo_groups[role]) &&
        alltrue([for group in concat(var.access.ldap.login_groups[role], var.access.ldap.sudo_groups[role]) : can(regex("^[a-zA-Z0-9_.-]+$", group))]) &&
        alltrue([for group in var.access.ldap.sudo_groups[role] : contains(var.access.ldap.login_groups[role], group)])
      ]) &&
      alltrue([for role in keys(var.vms) : contains(keys(var.access.bootstrap_password_hash_files), role)]) &&
      alltrue([for file in concat(values(var.access.bootstrap_password_hash_files), values(var.access.ldap.environment_files)) : startswith(file, "/var/lib/") && !strcontains(file, "..") && can(regex("^/[A-Za-z0-9_./-]+$", file))]) &&
      (var.access.ldap.ca_certificate_file == null ? true : startswith(var.access.ldap.ca_certificate_file, "/") && !strcontains(var.access.ldap.ca_certificate_file, ".."))
    )
    error_message = "Use distinct normal/bootstrap usernames, a 0..15 minute sudo timeout, LDAPS with safe DNs and per-VM group maps, declared VM roles, and absolute runtime credential paths under /var/lib/."
  }
}

variable "secrets" {
  description = "References to SOPS-encrypted files, never secret values or age keys. Paths are relative to proxmox/. Decryption happens on the workstation, which pushes each VM only its own values into memory."
  type = map(object({
    encrypted_file = optional(string)
  }))
  validation {
    condition = alltrue([
      for secret in values(var.secrets) : secret.encrypted_file == null ? true : endswith(secret.encrypted_file, ".sops.yaml") && !startswith(secret.encrypted_file, "/") && !strcontains(secret.encrypted_file, "..")
    ])
    error_message = "Encrypted files must be relative *.sops.yaml paths. Age keys never belong in configuration."
  }
}

variable "caddy" {
  description = "Private proxy address, image/plugin versions, runtime paths, and HTTP/TCP routes. OVH credentials stay in a runtime env file."
  type = object({
    address            = string
    version            = string
    ovh_plugin_ref     = string
    layer4_plugin_ref  = string
    ovh_endpoint       = string
    dns_resolvers      = list(string)
    compose_directory  = string
    data_volume_name   = string
    config_volume_name = string
    http_port          = number
    https_port         = number
    private_sources    = list(string)
    # Extra addresses for sites with a different audience than the main one (name => address).
    listeners = optional(map(string), {})
    http_routes = map(object({
      upstream = string
      stream   = optional(bool, false)
      listener = optional(string)
      # Only these may open the site. Needs its own listener.
      sources = optional(list(string))
      # For an https upstream with a private authority: the name in its certificate, and
      # that authority's certificate (base64 DER).
      tls = optional(object({
        server_name = string
        authority   = string
      }))
    }))
    tcp_routes = map(list(string))
  })
  validation {
    condition = (
      try(cidrcontains(var.networks.tech.cidr, "${var.caddy.address}/32"), false)
    )
    error_message = "Caddy must have a valid private address on the technical network."
  }
  validation {
    condition = alltrue([for address in values(var.caddy.listeners) :
      try(cidrcontains(var.networks.tech.cidr, "${address}/32"), false) && address != var.caddy.address &&
      !contains([for vm in values(var.vms) : try(split("/", vm.address)[0], "")], address)
    ]) && length(distinct(values(var.caddy.listeners))) == length(var.caddy.listeners)
    error_message = "Extra Caddy addresses must be distinct, on the technical network, and not used by a VM."
  }
  validation {
    condition = (
      var.caddy.http_port >= 1 && var.caddy.http_port <= 65535 &&
      var.caddy.https_port >= 1 && var.caddy.https_port <= 65535 &&
      alltrue([for s in var.caddy.private_sources : can(cidrhost(s, 0))]) &&
      alltrue([for r in var.caddy.http_routes : can(regex("^https?://", r.upstream)) && (r.listener == null ? true : contains(keys(var.caddy.listeners), r.listener))]) &&
      alltrue([for r in var.caddy.http_routes : r.sources == null ? true : r.listener != null && length(r.sources) > 0 && alltrue([for s in r.sources : can(cidrhost(s, 0))])]) &&
      alltrue([for r in var.caddy.http_routes : r.tls == null ? true : startswith(r.upstream, "https://") && can(regex("^[a-zA-Z0-9.-]+$", r.tls.server_name)) && can(regex("^[A-Za-z0-9+/]+=*$", r.tls.authority))]) &&
      alltrue([for port, targets in var.caddy.tcp_routes : can(regex("^[0-9]+$", port)) && alltrue([for t in targets : can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+:[0-9]+$", t))])]) &&
      startswith(var.caddy.compose_directory, "/") && !strcontains(var.caddy.compose_directory, "..")
    )
    error_message = "Caddy needs valid ports, CIDR sources (on a route only with its own listener), URL upstreams, a base64 authority for https ones, host:port TCP targets, and an absolute compose directory."
  }
}

variable "apps" {
  description = "Private cluster apps behind ksbh and an Authentik login. Names are labels under the domain; address is the ksbh service VIP; grafana is the name that also gets an Authentik login of its own."
  type = object({
    domain    = string
    client_id = string
    slug      = string
    address   = string
    groups    = list(string)
    names     = list(string)
    grafana   = optional(string)
    # Names under the domain for services with an address of their own, not behind ksbh.
    services = optional(map(string), {})
    # Names that only admin_groups may open.
    admin_names = optional(list(string), [])
    # Full names under other domains, also only for admin_groups.
    admin_hosts  = optional(list(string), [])
    admin_groups = optional(list(string), ["administrators"])
    # Username and password login for media apps, as a directory of its own.
    media_directory = optional(object({
      base_dn       = string
      bind_username = string
    }))
  })
  default = null
  validation {
    condition = var.apps == null ? true : (
      can(regex("^([a-z0-9-]+\\.)+[a-z]+$", var.apps.domain)) && var.apps.domain != var.public_domain &&
      alltrue([for name in concat(var.apps.names, [var.apps.client_id, var.apps.slug]) : can(regex("^[a-z0-9-]+$", name))]) &&
      contains(var.bgp.service_prefixes, "${var.apps.address}/32") &&
      alltrue([for name, address in var.apps.services : can(regex("^[a-z0-9-]+$", name)) && !contains(var.apps.names, name) && contains(var.bgp.service_prefixes, "${address}/32")]) &&
      alltrue([for group in concat(var.apps.groups, var.apps.admin_groups) : contains(keys(var.identity.groups), group)]) &&
      alltrue([for name in var.apps.admin_names : contains(var.apps.names, name)]) &&
      alltrue([for host in var.apps.admin_hosts : can(regex("^([a-z0-9-]+\\.)+[a-z]+$", host)) && !endswith(".${host}", ".${var.public_domain}")]) &&
      (var.apps.media_directory == null ? true : !endswith(var.apps.media_directory.base_dn, var.access.ldap.base_dn)) &&
      (var.apps.grafana == null ? true : contains(var.apps.names, var.apps.grafana))
    )
    error_message = "Apps need their own domain, plain labels, known groups, a directory outside the servers' base DN, and an address listed in bgp.service_prefixes."
  }
}

variable "monitoring" {
  description = "Service VIPs in the cluster: where every VM sends its journal (null keeps logs on the VMs), and where CrowdSec reads the web logs (null reads none)."
  type = object({
    log_gateway = optional(string)
    log_reader  = optional(string)
  })
  default = {}
  validation {
    condition     = var.monitoring.log_gateway == null ? true : contains(var.bgp.service_prefixes, "${var.monitoring.log_gateway}/32")
    error_message = "The log gateway must be listed in bgp.service_prefixes."
  }
  validation {
    condition     = var.monitoring.log_reader == null ? true : contains(var.bgp.service_prefixes, "${var.monitoring.log_reader}/32")
    error_message = "The log reader must be listed in bgp.service_prefixes."
  }
}

variable "talos" {
  description = "Talos cluster inputs: pinned installer/ISO, CIDRs, control-plane VIP, and node inventory. Selected nodes also need a real direct-disk path."
  type = object({
    version           = string
    iso_path          = string
    iso_sha256        = string
    installer_image   = string
    install_disk      = string
    interface_name    = string
    control_plane_vip = string
    pod_cidr          = string
    service_cidr      = string
    cluster_dns_ip    = string
    nodes = map(object({
      name               = string
      vm_id              = number
      address            = string
      mac                = string
      cpu_cores          = number
      memory_mib         = number
      disk_size_gib      = number
      direct_disk_path   = string
      data_disk_size_gib = optional(number, 0)
      started            = optional(bool, false)
      on_boot            = optional(bool, true)
    }))
  })
  validation {
    condition = (
      can(regex("^v[0-9]+\\.[0-9]+\\.[0-9]+$", var.talos.version)) &&
      can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", var.talos.control_plane_vip)) && try(cidrcontains(var.networks.k8s.cidr, "${var.talos.control_plane_vip}/32"), false) &&
      can(cidrhost(var.talos.pod_cidr, 0)) && can(cidrhost(var.talos.service_cidr, 0)) && can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", var.talos.cluster_dns_ip)) &&
      try(cidrcontains(var.talos.service_cidr, "${var.talos.cluster_dns_ip}/32"), false) &&
      can(regex("^/dev/[A-Za-z0-9/_-]+$", var.talos.install_disk)) &&
      can(regex("^[A-Za-z0-9_.-]+$", var.talos.interface_name)) &&
      length(var.talos.nodes) > 0 &&
      alltrue([for node in values(var.talos.nodes) :
        node.vm_id >= 100 && floor(node.vm_id) == node.vm_id && can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+$", node.address)) &&
        try(cidrcontains(var.networks.k8s.cidr, "${node.address}/32"), false) &&
        can(regex("^([0-9a-f]{2}:){5}[0-9a-f]{2}$", node.mac)) &&
        node.cpu_cores >= 1 && node.memory_mib >= 1024 && node.disk_size_gib >= 16 &&
        can(regex("^/dev/disk/by-id/[A-Za-z0-9_.-]+$", node.direct_disk_path))
      ]) &&
      length(distinct([for node in values(var.talos.nodes) : node.vm_id])) == length(var.talos.nodes) &&
      length(distinct([for node in values(var.talos.nodes) : lower(node.mac)])) == length(var.talos.nodes) &&
      length(distinct([for node in values(var.talos.nodes) : node.address])) == length(var.talos.nodes)
    )
    error_message = "Talos needs versioned inputs, K8s-subnet addresses, unique node IDs/MACs/addresses, and /dev/disk/by-id direct-disk paths."
  }
}

variable "bgp" {
  description = "FRR/Cilium BGP ASNs and the service VIP prefixes the router learns and filters."
  type = object({
    router_asn       = number
    node_asn         = number
    service_prefixes = list(string)
  })
  validation {
    condition = (
      var.bgp.router_asn >= 1 && var.bgp.router_asn <= 4294967295 &&
      var.bgp.node_asn >= 1 && var.bgp.node_asn <= 4294967295 && var.bgp.router_asn != var.bgp.node_asn &&
      alltrue([for p in var.bgp.service_prefixes : can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+\\.[0-9]+/32$", p))])
    )
    error_message = "Use distinct 32-bit ASNs and /32 service prefixes inside the services subnet."
  }
}

variable "provision" {
  description = "Only listed standalone NixOS roles and Talos nodes are provisioned. Defaults create no VMs."
  type = object({
    nixos = optional(map(object({
      image_path         = string
      image_sha256       = string
      configuration_path = optional(string)
      started            = optional(bool, false)
      on_boot            = optional(bool, true)
      uploaded           = optional(bool, false)
    })), {})
    talos = optional(list(string), [])
  })
  default = {}
  validation {
    condition = (
      alltrue([for role, input in var.provision.nixos : contains(keys(var.vms), role) &&
        endswith(input.image_path, ".qcow2") && can(regex("^[0-9a-f]{64}$", input.image_sha256))
      ]) && length(distinct(var.provision.talos)) == length(var.provision.talos) &&
      alltrue([for node in var.provision.talos : contains(keys(var.talos.nodes), node)])
    )
    error_message = "Provision only declared roles; NixOS images need QCOW2 paths/checksums and Talos nodes must be declared."
  }
  validation {
    condition = length(var.provision.talos) == 0 || (
      can(regex("^v[0-9]+\\.[0-9]+\\.[0-9]+$", var.talos.version)) &&
      startswith(var.talos.iso_path, "../") && endswith(var.talos.iso_path, ".iso") &&
      can(regex("^[0-9a-f]{64}$", var.talos.iso_sha256)) &&
      can(regex("^factory\\.talos\\.dev/installer/[a-f0-9]+:v[0-9]+\\.[0-9]+\\.[0-9]+$", var.talos.installer_image)) &&
      endswith(var.talos.installer_image, ":${var.talos.version}") &&
      can(regex("^/dev/[A-Za-z0-9/_-]+$", var.talos.install_disk)) &&
      can(regex("^[A-Za-z0-9_.-]+$", var.talos.interface_name)) &&
      alltrue([for node in var.provision.talos :
        !strcontains(var.talos.nodes[node].direct_disk_path, "REPLACE")
      ])
    )
    error_message = "Provisioning Talos requires a version-matched installer, reviewed ISO SHA-256, valid install settings, and real direct-disk paths for selected nodes."
  }
}

variable "identity" {
  description = "Public identity settings; signing keys and client secrets are runtime files."
  type = object({
    groups                     = map(string)
    signing_certificate_name   = string
    blueprint_environment_file = string
    ssh = object({
      hostname        = string
      port            = number
      client_id       = string
      slug            = string
      lifetime        = string
      state_directory = string
      password_file   = string
      username_claim  = string
    })
    kubernetes = object({
      client_id                  = string
      slug                       = string
      endpoint                   = string
      cluster_name               = string
      username_prefix            = string
      groups_prefix              = string
      redirect_uri               = string
      technical_namespaces       = list(string)
      admin_certificate_lifetime = string
    })
    proxmox = object({
      client_id = string
      slug      = string
    })
  })
  validation {
    condition = (
      alltrue([for name in [var.identity.ssh.client_id, var.identity.ssh.slug, var.identity.kubernetes.client_id, var.identity.kubernetes.slug, var.identity.proxmox.client_id, var.identity.proxmox.slug] :
      can(regex("^[a-z0-9-]+$", name))]) &&
      can(regex("^https://[^/@?#]+:[0-9]+$", var.identity.kubernetes.endpoint)) &&
      can(regex("^http://localhost:[0-9]+/$", var.identity.kubernetes.redirect_uri)) &&
      can(regex("^[0-9]+h$", var.identity.kubernetes.admin_certificate_lifetime)) &&
      var.identity.ssh.port >= 1 && var.identity.ssh.port <= 65535 &&
      can(regex("^[0-9]+h$", var.identity.ssh.lifetime)) &&
      alltrue([for p in [var.identity.blueprint_environment_file, var.identity.ssh.state_directory, var.identity.ssh.password_file] : startswith(p, "/var/lib/") && !strcontains(p, "..") && can(regex("^/[A-Za-z0-9_./-]+$", p))])
    )
    error_message = "Identity needs slug-like client IDs, a Kubernetes HTTPS endpoint with a localhost redirect, hour lifetimes, and /var/lib runtime paths."
  }
}

variable "netbird" {
  description = "Self-hosted NetBird control plane, overlay, routing peer, and explicit resource policies."
  type = object({
    hostname              = string
    public_access_enabled = bool
    server_image          = string
    dashboard_image       = string
    # Off once Authentik is linked and one of its users is a NetBird administrator.
    email_login_enabled    = optional(bool, true)
    http_port              = number
    dashboard_port         = number
    stun_port              = number
    client_id              = string
    slug                   = string
    environment_file       = string
    activation_file        = string
    router_setup_key_file  = string
    router_activation_file = string
    interface              = string
    peer_port              = number
    overlay_cidr           = string
    router_peer_id         = optional(string)
    default_policy_id      = optional(string)
    peer_login_expiration  = number
    resources = map(object({
      address  = string
      groups   = list(string)
      protocol = string
      ports    = list(number)
    }))
  })
  validation {
    condition = (
      can(regex("^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.netbird.hostname)) &&
      can(regex("^[a-z0-9-]+$", var.netbird.client_id)) && can(regex("^[a-z0-9-]+$", var.netbird.slug)) &&
      alltrue([for p in [var.netbird.http_port, var.netbird.dashboard_port, var.netbird.stun_port, var.netbird.peer_port] :
      p >= 1 && p <= 65535 && floor(p) == p]) &&
      can(cidrhost(var.netbird.overlay_cidr, 0)) &&
      can(regex("^[a-z0-9-]+$", var.netbird.interface)) &&
      var.netbird.peer_login_expiration > 0 &&
      alltrue([for r in values(var.netbird.resources) :
        can(cidrhost(r.address, 0)) && contains(["tcp", "udp"], r.protocol) &&
        length(r.ports) > 0 && alltrue([for p in r.ports : p >= 1 && p <= 65535]) &&
        alltrue([for g in r.groups : contains(values(var.identity.groups), g) || contains(keys(var.identity.groups), g)])
      ]) &&
      alltrue([for p in [var.netbird.environment_file, var.netbird.activation_file, var.netbird.router_setup_key_file, var.netbird.router_activation_file] : startswith(p, "/var/lib/") && !strcontains(p, "..") && can(regex("^/[A-Za-z0-9_./-]+$", p))]) &&
      contains(keys(var.vms), "netbird") && try(var.vms.netbird.network == "tech", false)
    )
    error_message = "NetBird needs a valid hostname, distinct valid ports, an overlay CIDR, declared tech-network VM, resource policies with known groups, and /var/lib runtime files."
  }
}
