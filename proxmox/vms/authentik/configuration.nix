{ lib, pkgs, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  p = import ./parameters.nix;
  host = infra.authentik;
  ip = address: builtins.head (lib.splitString "/" address);
  network = infra.networks.${host.network};
in
{
  imports = [ ../../nix/image.nix (import ../../nix/access.nix { role = "authentik"; }) ./services.nix ./ssh-ca.nix ];

  networking.hostName = host.name;
  networking.domain = infra.internal_domain;
  networking.useDHCP = false;
  networking.useNetworkd = true;
  networking.nameservers = [ (ip network.address) ];
  services.resolved.enable = false;
  time.timeZone = infra.timezone;
  system.stateVersion = "26.05";

  systemd.network.links."10-technical" = {
    matchConfig.MACAddress = host.mac;
    linkConfig.Name = "technical";
  };
  systemd.network.networks."20-technical" = {
    matchConfig.Name = "technical";
    address = [ host.address ];
    routes = [ { Gateway = ip network.address; } ];
    networkConfig = { DHCP = "no"; IPv6AcceptRA = false; LinkLocalAddressing = "no"; };
  };

  networking.nftables.enable = true;
  networking.firewall.extraInputRules = ''
    iifname "technical" ip saddr ${ip infra.workstation.address} tcp dport 22 accept
    iifname "technical" ip saddr ${ip network.address} tcp dport 22 accept
    iifname "technical" ip saddr ${infra.caddy.address} tcp dport ${toString infra.authentik.http_port} accept
    iifname "technical" ip saddr ${infra.caddy.address} tcp dport ${toString infra.authentik.ldap_port} accept
  '';
  environment.systemPackages = [ pkgs.curl pkgs.sops ];
  nix.settings.experimental-features = [ "nix-command" "flakes" ];

  assertions = [
    { assertion = p.encryptedSecretsFile != null; message = "Required encrypted configuration is unavailable."; }
  ];
}
