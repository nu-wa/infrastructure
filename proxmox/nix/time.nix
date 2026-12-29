# One clock for the whole network: the router takes the time from public servers and serves it,
# and every other guest asks the router. Talos nodes do the same (vms/talos/access.nix). The
# Proxmox host keeps to public servers: it starts before the router, which is one of its guests.
{ role, settings }:
{ lib, ... }:
let
  address = cidr: builtins.head (lib.splitString "/" cidr);
  internal = builtins.removeAttrs settings.networks [ "wan" ];
in
if role == "router" then {
  services.chrony = {
    enable = true;
    extraConfig = ''
      ${lib.concatMapStringsSep "\n" (network: "allow ${network.cidr}") (builtins.attrValues internal)}
      # Without the internet the guests still agree with each other.
      local stratum 10
    '';
  };
} else {
  networking.timeServers = [ (address settings.networks.${settings.vms.${role}.network}.address) ];
}
