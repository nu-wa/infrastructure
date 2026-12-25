{ config, lib, modulesPath, pkgs, ... }:
let
  configuration = pkgs.writeText "configuration.json" (builtins.readFile ../generated/configuration.json);
in
{
  imports = [ "${modulesPath}/profiles/qemu-guest.nix" ];

  boot.growPartition = true;

  programs.zsh.enable = true;
  users.defaultUserShell = pkgs.zsh;
  environment.systemPackages = with pkgs; [ neovim ];

  assertions = [
    {
      assertion = config.fileSystems."/".device == "/dev/disk/by-label/nixos";
      message = "VM image: root must match the builder's nixos filesystem label.";
    }
    {
      assertion = config.fileSystems."/boot".device == "/dev/disk/by-label/ESP";
      message = "VM image: /boot must match the builder's ESP filesystem label.";
    }
  ];

  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = false;
  fileSystems."/" = { device = "/dev/disk/by-label/nixos"; fsType = "ext4"; autoResize = true; };
  fileSystems."/boot" = { device = "/dev/disk/by-label/ESP"; fsType = "vfat"; };
  services.qemuGuest.enable = true;

  # Serial console: the kernel logs to it and a login prompt runs on it, so `qm terminal`
  # on the Proxmox host reaches the guest without its network or the router.
  boot.kernelParams = [ "console=tty0" "console=ttyS0,115200" ];
  systemd.services."serial-getty@ttyS0".enable = true;

  system.build.vmImage = import "${modulesPath}/../lib/make-disk-image.nix" {
    inherit config lib pkgs;
    name = "nixos-${config.networking.hostName}-image";
    baseName = "nixos-${config.networking.hostName}";
    format = "qcow2";
    partitionTableType = "efi";
    diskSize = 16384;
    bootSize = "512M";
    label = "nixos";
    installBootLoader = true;
    touchEFIVars = false;
    copyChannel = false;
    postVM = ''cp ${configuration} "$out/configuration.json"'';
  };
}
