{ config, lib, pkgs, ... }:
let
  p = import ./parameters.nix;
in
{
  imports = [ ./image.nix (import ../../nix/access.nix { role = "router"; }) ./networking.nix ./firewall.nix ./dns.nix ./netbird.nix ./bgp.nix ];

  networking.hostName = p.infra.router.name;
  networking.domain = p.infra.internal_domain;
  time.timeZone = p.infra.timezone;
  system.stateVersion = "26.05";

  environment.systemPackages = [ pkgs.tcpdump ];

  assertions = [
    { assertion = p.bgpExportPrefixes != null; message = "Required routing settings are incomplete."; }
  ];
}
