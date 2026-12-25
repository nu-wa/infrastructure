{
  description = "Proxmox NixOS VMs";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    sops-nix = {
      url = "github:Mic92/sops-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, sops-nix, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      lib = nixpkgs.lib;

      # One NixOS configuration per VM role.
      roles = {
        router = ./vms/router/configuration.nix;
        workstation = ./vms/workstation/configuration.nix;
        database = ./vms/database/configuration.nix;
        authentik = ./vms/authentik/configuration.nix;
        netbird = ./vms/netbird/configuration.nix;
        caddy = ./vms/caddy/configuration.nix;
        garage = ./vms/garage/configuration.nix;
        forgejo = ./vms/forgejo/configuration.nix;
        runner = ./vms/runner/configuration.nix;
        harbor = ./vms/harbor/configuration.nix;
        nfs = ./vms/nfs/configuration.nix;
        crowdsec = ./vms/crowdsec/configuration.nix;
      };

      nixosConfigurations = lib.mapAttrs
        (role: path: nixpkgs.lib.nixosSystem {
          inherit system;
          # Every guest decrypts its own secrets (see nix/secrets.nix).
          modules = [ sops-nix.nixosModules.sops path (import ./nix/monitoring.nix { inherit role; }) ];
        })
        roles;

      # Disk images. The router has its own image builder; every other role uses vmImage.
      images = lib.mapAttrs' (role: cfg:
        lib.nameValuePair "${role}-image"
          (if role == "router" then cfg.config.system.build.routerImage else cfg.config.system.build.vmImage))
        nixosConfigurations;

      # Docker Compose bundles, built from each role's compose.nix.
      composeRoles = [ "harbor" "forgejo" "runner" "caddy" "garage" ];
      composes = lib.genAttrs (map (role: "${role}-compose") composeRoles)
        (name: (import (./vms + "/${lib.removeSuffix "-compose" name}/compose.nix") { inherit pkgs; }).package);
    in
    {
      inherit nixosConfigurations;

      packages.${system} = images // composes // {
        talos-access = (import ./vms/talos/access.nix { inherit pkgs; }).package;
        proxmox-host = (import ./host/render.nix { inherit pkgs; }).package;
      };
    };
}
