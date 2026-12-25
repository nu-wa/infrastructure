{ config, lib, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  nfs = infra.nfs;
in
{
  imports = [ (import ../../nix/service-vm.nix { role = "nfs"; }) ];

  fileSystems.${nfs.data_directory} = {
    device = "/dev/disk/by-label/${nfs.data_label}";
    fsType = "xfs";
    options = [ "nofail" "noatime" ];
  };

  services.nfs.server = {
    enable = true;
    exports = lib.concatStringsSep "\n" nfs.export_rules;
  };
  systemd.services.nfs-server.unitConfig.ConditionPathIsMountPoint = nfs.data_directory;
  networking.firewall.extraInputRules = ''
    iifname "uplink" ip saddr { ${lib.concatStringsSep ", " nfs.client_cidrs} } tcp dport 2049 accept
  '';
}
