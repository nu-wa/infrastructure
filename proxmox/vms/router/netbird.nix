{ config, lib, ... }:
let
  s = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  n = s.netbird;
in {
  services.netbird = {
    useRoutingFeatures = "server";
    clients.infrastructure = {
      interface = n.interface;
      port = n.peer_port;
      openFirewall = false;
      openInternalFirewall = false;
      environment = {
        NB_MANAGEMENT_URL = "https://${n.hostname}";
        NB_DISABLE_DNS = "true";
      };
      login = { enable = true; setupKeyFile = n.router_setup_key_file; };
    };
  };
  systemd.services.netbird-infrastructure.unitConfig.ConditionPathExists = n.router_activation_file;
  systemd.services.netbird-infrastructure-login.unitConfig.ConditionPathExists = n.router_activation_file;
  networking.nftables.tables.netbird-boundary = {
    family = "inet";
    content = ''
      chain input {
        type filter hook input priority filter - 5; policy accept;
        iifname "${n.interface}" ip saddr != ${n.overlay_cidr} drop
      }
      chain forward {
        type filter hook forward priority filter - 5; policy accept;
        iifname "${n.interface}" ip saddr != ${n.overlay_cidr} drop
      }
    '';
  };
}
