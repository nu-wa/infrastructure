let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  ip = address: builtins.head (builtins.split "/" address);
in
{
  inherit infra ip;
  gateway = name: ip infra.networks.${name}.address;
  adminAuthorizedKeys = infra.access.admin_authorized_keys;

  workstation = ip infra.workstation.address;
  caddy = infra.caddy.address;
  # The ones the cluster may use too: not those of a site that lists its own visitors.
  caddyListeners = builtins.attrValues (builtins.removeAttrs infra.caddy.listeners
    (map (route: route.listener) (builtins.filter (route: (route.sources or null) != null) (builtins.attrValues infra.caddy.http_routes))));
  apps = infra.apps or null;

  bgpPeers = infra.talos.addresses;
  servicePrefixes = infra.bgp.service_prefixes;

  bgpExportPrefixes = infra.router.bgp_export_prefixes;

  publicForwards = infra.router.public_forwards;

  interfaces = infra.networks;
  publicIngressAddresses = infra.router.public_ingress_addresses;

}
