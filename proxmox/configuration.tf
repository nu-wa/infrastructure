locals {
  configuration = merge(var.vms, {
    vms             = var.vms
    public_domain   = var.public_domain
    internal_domain = var.internal_domain
    timezone        = var.timezone
    lab             = var.lab
    proxmox         = merge({ for key, value in var.proxmox : key => value if !contains(["endpoint", "image_datastore_id", "iso_datastore_id", "disk_datastore_id"], key) }, { gui_url = coalesce(var.proxmox.gui_url, var.proxmox.endpoint) })
    networks        = var.networks
    host            = var.host
    router          = merge(var.vms.router, var.router)
    authentik       = merge(var.vms.authentik, var.authentik)
    database        = merge(try(var.vms.database, {}), var.database)
    harbor          = var.harbor
    garage          = var.garage
    access          = var.access
    secrets         = var.secrets
    caddy           = var.caddy
    apps            = var.apps
    nightshift      = var.nightshift
    mailarr         = var.mailarr
    penpot          = var.penpot
    monitoring      = var.monitoring
    talos           = merge(var.talos, { addresses = [for node in values(var.talos.nodes) : node.address] })
    bgp             = var.bgp
    identity        = var.identity
    dns             = var.dns
    netbird         = merge(var.vms.netbird, var.netbird)
    forgejo         = var.forgejo
    runner          = var.runner
    nfs             = var.nfs
  })
}
