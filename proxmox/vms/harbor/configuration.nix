{ ... }: {
  imports = [ (import ../../nix/service-vm.nix { role = "harbor"; }) ];
}
