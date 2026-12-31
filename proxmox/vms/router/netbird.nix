{ config, lib, ... }:
let
  s = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  n = s.netbird;
  ip = address: builtins.head (lib.splitString "/" address);
  publicIp = role:
    if role == "primary" then ip s.host.public_address
    else ip s.host.additional_public_addresses.${role};
  candidateForwardMatches = forward:
    forward.protocol == "udp" &&
    forward.port == n.peer_port &&
    forward.destination == ip (s.networks.wan.address) &&
    (if (forward ? destination_port) && forward.destination_port != null then forward.destination_port else forward.port) == n.peer_port &&
    publicIp (forward.public_ip) == n.public_candidate_ip;
in {
  services.netbird = {
    useRoutingFeatures = "server";
    clients.infrastructure = {
      interface = n.interface;
      port = n.peer_port;
      # configuration.tf generates the matching public UDP forward to this router.
      config.NATExternalIPs = lib.optionals (n.public_candidate_ip != null) [
        "${n.public_candidate_ip}/wan"
      ];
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
  assertions = [
    {
      assertion = n.public_candidate_ip == null || builtins.any candidateForwardMatches s.router.public_forwards;
      message = "The NetBird public candidate needs its matching UDP forward to the router WAN address.";
    }
  ];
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
