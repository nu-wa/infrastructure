{ config, lib, pkgs, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  host = infra.workstation;
  ip = address: builtins.head (lib.splitString "/" address);
  network = infra.networks.${host.network};
in
{
  imports = [ ../../nix/image.nix (import ../../nix/access.nix { role = "workstation"; }) ../../nix/netbird-peer.nix ];
  networking.hostName = host.name;
  networking.domain = infra.internal_domain;
  networking.useDHCP = false;
  networking.useNetworkd = true;
  networking.nameservers = [ (ip network.address) ];
  time.timeZone = infra.timezone;
  system.stateVersion = "26.05";
  services.resolved.enable = false;

  systemd.network.links."10-management" = {
    matchConfig.MACAddress = host.mac;
    linkConfig.Name = "management";
  };
  systemd.network.networks."20-management" = {
    matchConfig.Name = "management";
    address = [ host.address ];
    routes = [ { Gateway = ip network.address; } ];
    networkConfig = { DHCP = "no"; IPv6AcceptRA = false; LinkLocalAddressing = "no"; };
  };

  networking.nftables.enable = true;
  networking.firewall.extraInputRules = ''
    iifname "management" ip saddr { ${ip network.address}, ${infra.proxmox.management_address} } tcp dport 22 accept
  '';

  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    trusted-users = [ "root" ];
    auto-optimise-store = true;
  };
  # Deployments run from here. mise installs the tool versions pinned in mise.toml, and
  # nix-ld lets those downloaded binaries run.
  programs.nix-ld.enable = true;
  environment.etc."infra-workstation".text = "The infra CLI connects directly from this machine.\n";
  environment.systemPackages = with pkgs; [ git jq mise openssh sops step-cli talosctl kubectl kubelogin-oidc age gcc openssl ];

}
