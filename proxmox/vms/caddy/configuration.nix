{ ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
in
{
  imports = [ (import ../../nix/service-vm.nix { role = "caddy"; }) ../../nix/netbird-peer.nix ];

  # /32, so that connections Caddy opens itself always come from its main address, the only
  # one that Authentik, Forgejo and the router accept as the proxy.
  systemd.network.networks."20-uplink".address =
    map (address: "${address}/32") (builtins.attrValues infra.caddy.listeners);
}
