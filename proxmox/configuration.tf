locals {
  netbird_stun_forwards = [
    for forward in var.router.public_forwards : forward
    if forward.protocol == "udp" && forward.port == var.netbird.stun_port
  ]
  # Exactly one STUN forward selects the public address shared by NetBird and the
  # router's fixed direct-P2P candidate. Without one, both stay disabled.
  netbird_stun_forward = length(local.netbird_stun_forwards) == 0 ? null : one(local.netbird_stun_forwards)
  netbird_public_candidate_ip = local.netbird_stun_forward == null ? null : (
    local.netbird_stun_forward.public_ip == "primary" ?
    split("/", var.host.public_address)[0] :
    split("/", var.host.additional_public_addresses[local.netbird_stun_forward.public_ip])[0]
  )
  # Reuse an identical manual forward, but reject conflicts instead of letting
  # rule order decide which destination wins.
  netbird_peer_forward = local.netbird_stun_forward == null ? null : one([
    for forward in distinct(concat(
      var.router.public_forwards,
      [{
        public_ip        = local.netbird_stun_forward.public_ip
        protocol         = "udp"
        port             = var.netbird.peer_port
        destination      = split("/", var.networks.wan.address)[0]
        destination_port = var.netbird.peer_port
      }]
    )) : forward
    if forward.protocol == "udp" &&
    forward.port == var.netbird.peer_port &&
    forward.public_ip == local.netbird_stun_forward.public_ip
  ])

  configuration = merge(var.vms, {
    vms             = var.vms
    public_domain   = var.public_domain
    internal_domain = var.internal_domain
    timezone        = var.timezone
    lab             = var.lab
    proxmox         = merge({ for key, value in var.proxmox : key => value if !contains(["endpoint", "image_datastore_id", "iso_datastore_id", "disk_datastore_id"], key) }, { gui_url = coalesce(var.proxmox.gui_url, var.proxmox.endpoint) })
    networks        = var.networks
    host            = var.host
    router = merge(var.vms.router, var.router, {
      public_forwards = distinct(concat(
        var.router.public_forwards,
        local.netbird_peer_forward == null ? [] : [local.netbird_peer_forward]
      ))
    })
    authentik  = merge(var.vms.authentik, var.authentik)
    database   = merge(try(var.vms.database, {}), var.database)
    harbor     = var.harbor
    garage     = var.garage
    access     = var.access
    secrets    = var.secrets
    caddy      = var.caddy
    apps       = var.apps
    nightshift = var.nightshift
    mailarr    = var.mailarr
    penpot     = var.penpot
    monitoring = var.monitoring
    talos      = merge(var.talos, { addresses = [for node in values(var.talos.nodes) : node.address] })
    bgp        = var.bgp
    identity   = var.identity
    dns        = var.dns
    netbird = merge(var.vms.netbird, var.netbird, {
      public_candidate_ip = local.netbird_public_candidate_ip
    })
    forgejo = var.forgejo
    runner  = var.runner
    nfs     = var.nfs
  })
}
