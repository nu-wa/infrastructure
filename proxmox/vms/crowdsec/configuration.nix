{ ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
in
{
  # The API, for the web page in the cluster.
  networking.firewall.extraInputRules = "ip saddr ${infra.networks.k8s.cidr} tcp dport 8080 accept";
  imports = [
    (import ../../nix/service-vm.nix { role = "crowdsec"; })
    ./engine.nix
    ./logs.nix
  ];
}
