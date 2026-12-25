{ lib, ... }:
let
  p = import ./parameters.nix;
in
{
  networking.useDHCP = false;
  networking.useNetworkd = true;
  services.resolved.enable = false;
  networking.nameservers = [ "127.0.0.1" ];

  systemd.network.links = lib.mapAttrs' (name: nic: lib.nameValuePair "10-${name}" {
    matchConfig.MACAddress = nic.mac;
    linkConfig.Name = name;
  }) p.interfaces;

  systemd.network.networks = lib.mapAttrs' (name: nic: lib.nameValuePair "20-${name}" {
    matchConfig.Name = name;
    address = [ nic.address ] ++ lib.optionals (name == "wan") (builtins.attrValues p.publicIngressAddresses);
    linkConfig.MTUBytes = 1500;
    networkConfig = {
      DHCP = "no";
      IPv6AcceptRA = false;
      LinkLocalAddressing = "no";
    };
    routes = lib.optionals (name == "wan") [ {
      Gateway = p.infra.router.upstream_gateway;
      GatewayOnLink = true;
    } ];
  }) p.interfaces;

  systemd.network.config.networkConfig.ManageForeignRoutes = false;
  boot.kernel.sysctl = {
    "net.ipv4.ip_forward" = 1;
    "net.ipv4.conf.all.rp_filter" = 2;
    "net.ipv4.conf.default.rp_filter" = 2;
    "net.ipv4.conf.all.accept_redirects" = 0;
    "net.ipv4.conf.default.accept_redirects" = 0;
    "net.ipv4.conf.all.send_redirects" = 0;
    "net.ipv4.conf.default.send_redirects" = 0;
  };
}
