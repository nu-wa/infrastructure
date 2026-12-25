{ ... }:
{
  imports = [
    (import ../../nix/service-vm.nix { role = "crowdsec"; })
    ./engine.nix
  ];
}
