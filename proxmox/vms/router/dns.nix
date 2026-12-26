{ lib, ... }:
let
  p = import ./parameters.nix;
  routeLabel = name:
    if p.infra.public_domain == p.infra.internal_domain && builtins.hasAttr name p.infra.vms then "${name}-proxy" else name;
  vmRecords = lib.mapAttrs' (role: vm:
    lib.nameValuePair "${vm.name}.${p.infra.internal_domain}"
      (if role == "router" then p.gateway "mgmt" else p.ip vm.address)
  ) p.infra.vms;
  talosRecords = lib.mapAttrs' (_: node:
    lib.nameValuePair "${node.name}.${p.infra.internal_domain}" node.address
  ) p.infra.talos.nodes;
  caddyRecords = lib.mapAttrs' (name: route:
    lib.nameValuePair "${routeLabel name}.${p.infra.public_domain}"
      (if route.listener == null then p.caddy else p.infra.caddy.listeners.${route.listener})
  ) p.infra.caddy.http_routes;
  appRecords = lib.optionalAttrs (p.apps != null) (lib.genAttrs
    (map (name: "${name}.${p.apps.domain}") p.apps.names ++ p.apps.admin_hosts or [ ])
    (_: p.apps.address)
  // lib.mapAttrs' (name: lib.nameValuePair "${name}.${p.apps.domain}") (p.apps.services or { }));
  lab = p.infra.lab or { };
  labRecords = lib.optionalAttrs (lab.local_tls_enabled or false) {
    "${p.infra.authentik.public_hostname}" = p.caddy;
    "${p.infra.netbird.hostname}" = p.caddy;
  };
  kubernetesApiHostname = lib.removeSuffix ":6443" (lib.removePrefix "https://" p.infra.identity.kubernetes.endpoint);
  localRecords = caddyRecords // appRecords // vmRecords // talosRecords // labRecords // {
    "${p.infra.vms.router.name}.${p.infra.internal_domain}" = p.gateway "mgmt";
    "${p.infra.proxmox.node_name}.${p.infra.internal_domain}" = p.infra.proxmox.management_address;
    "${p.infra.identity.ssh.hostname}" = p.ip p.infra.authentik.address;
    "${kubernetesApiHostname}" = p.infra.talos.control_plane_vip;
    "${p.infra.netbird.name}-proxy.${p.infra.public_domain}" = p.caddy;
  };
in
{
  services.blocky = {
    enable = true;
    settings = {
      ports.dns = 53;
      ports.http = p.infra.dns.metrics_port;
      bootstrapDns = map (upstream: { inherit upstream; }) p.infra.dns.bootstrap_upstreams;
      upstreams.groups.default = p.infra.dns.upstreams;
      customDNS = {
        mapping = localRecords;
      };
      caching = { minTime = "5m"; maxTime = "30m"; maxItemsCount = 10000; };
      log = { level = "info"; format = "json"; privacy = p.infra.dns.log_privacy; };
      queryLog = {
        type = "console";
        fields = [ "clientIP" "question" "responseAnswer" "duration" ];
      };
      prometheus = { enable = true; path = "/metrics"; };
    };
  };
}
