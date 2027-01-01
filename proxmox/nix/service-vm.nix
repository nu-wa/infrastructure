{ role }:
{ config, lib, pkgs, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../generated/configuration.json);
  host = infra.vms.${role};
  network = infra.networks.${host.network};
  ip = address: builtins.head (lib.splitString "/" address);
  dockerRoles = [ "caddy" "garage" "forgejo" "runner" "harbor" ];
  composeDirectories = {
    caddy = infra.caddy.compose_directory;
    garage = infra.garage.compose_directory;
    forgejo = infra.forgejo.compose_directory;
    runner = infra.runner.compose_directory;
    harbor = infra.harbor.compose_directory;
  };
  sshSources = [ (ip infra.workstation.address) (ip network.address) ];
  composeDir = composeDirectories.${role} or null;
  bundle = if composeDir == null then null else
    (import (../vms + "/${role}/compose.nix") {
      inherit pkgs;
      settings = if role == "harbor" then infra.harbor else infra;
    }).package;
  localCaddy = role == "caddy" && infra.lab.local_tls_enabled;
  # With its secrets in memory, Harbor's generated configuration must live there too, so
  # Harbor's own prepare step runs before every start.
  harborPrepare = role == "harbor" && (infra.secrets.harbor.encrypted_file or null) != null;
  harbor = infra.harbor;
in
{
  imports = [ ./image.nix (import ./access.nix { inherit role; }) ./netbird-peer.nix ];

  networking.hostName = host.name;
  networking.domain = infra.internal_domain;
  networking.useDHCP = false;
  networking.useNetworkd = true;
  networking.nameservers = [ (ip network.address) ];
  services.resolved.enable = false;
  time.timeZone = infra.timezone;
  system.stateVersion = "26.05";

  systemd.network.links."10-uplink" = {
    matchConfig.MACAddress = host.mac;
    linkConfig.Name = "uplink";
  };
  systemd.network.networks."20-uplink" = {
    matchConfig.Name = "uplink";
    address = [ host.address ];
    routes = [ { Gateway = ip network.address; } ];
    networkConfig = { DHCP = "no"; IPv6AcceptRA = false; LinkLocalAddressing = "no"; };
  };

  networking.nftables.enable = true;
  networking.firewall.enable = true;
  networking.firewall.extraInputRules = ''
    ip saddr { ${lib.concatStringsSep ", " sshSources} } tcp dport 22 accept
  '';

  environment.systemPackages = with pkgs; [ curl git jq ]
    ++ lib.optionals (builtins.elem role dockerRoles) [ docker-compose ]
    ++ lib.optionals (role == "crowdsec") [ crowdsec ];
  nix.settings.experimental-features = [ "nix-command" "flakes" ];
  # Every `infra update` leaves the old system behind in the Nix store, and nothing ever removed it.
  # Weekly, everything older than two weeks goes (older system generations, so a rollback reaches
  # back two weeks); identical files in the store are stored once.
  nix.gc = {
    automatic = true;
    dates = "weekly";
    options = "--delete-older-than 14d";
    persistent = true;
  };
  nix.optimise.automatic = true;
  # The journal is otherwise capped at 10% of the disk. VictoriaLogs has the long-term copy.
  services.journald.settings.Journal.SystemMaxUse = "500M";

  virtualisation.docker.enable = builtins.elem role dockerRoles;
  # Every image version bump leaves the old image behind (Caddy: 6 GB of them). Weekly, the images no
  # container uses are removed; the running ones stay. The runner cleans up by itself, more often
  # (proxmox/vms/runner/configuration.nix).
  virtualisation.docker.autoPrune = lib.mkIf (builtins.elem role dockerRoles && role != "runner") {
    enable = true;
    dates = "weekly";
    flags = [ "--all" ];
  };
  systemd.tmpfiles.rules = lib.optionals (composeDir != null) [
    "d ${composeDir} 0750 root root -"
    "d /var/lib/infrastructure 0700 root root -"
  ];
  systemd.services = lib.optionalAttrs (composeDir != null) {
    "compose-${role}" = {
      description = "Run ${role} Compose project";
      wantedBy = [ "multi-user.target" ];
      after = [ "docker.service" "network-online.target" ];
      wants = [ "network-online.target" "docker.service" ];
      # Docker is in `wants`, not `requires`: on a slow first boot it can time out once and restart
      # itself, and a hard dependency would leave this unit failed for good.
      unitConfig = lib.optionalAttrs (!localCaddy) {
        ConditionPathExists = "/var/lib/infrastructure/${role}-start-approved";
      };
      restartTriggers = [ bundle ];
      partOf = lib.optionals harborPrepare [ "docker.service" ];
      path = [ pkgs.coreutils pkgs.docker ];
      preStart = ''
        cp -r --no-preserve=mode ${bundle}/. ${lib.escapeShellArg composeDir}/
        ${lib.optionalString (role == "caddy") ''
          docker volume create ${lib.escapeShellArg infra.caddy.data_volume_name} >/dev/null
          docker volume create ${lib.escapeShellArg infra.caddy.config_volume_name} >/dev/null
        ''}
        ${lib.optionalString harborPrepare ''
          mkdir -p /run/harbor-config ${composeDir}/common ${harbor.data_directory} ${harbor.log_directory}
          [ -L ${composeDir}/common/config ] || rm -rf ${composeDir}/common/config
          ln -sfn /run/harbor-config ${composeDir}/common/config
          # prepare also writes a compose file; ours is the one that is used.
          scratch=$(mktemp -d)
          cp ${bundle}/docker-compose.yml "$scratch/"
          docker run --rm -v "$scratch":/compose_location -v ${composeDir}/harbor.yml:/input/harbor.yml \
            -v ${harbor.data_directory}:/data -v /run/harbor-config:/config -v /var/run/docker.sock:/var/run/docker.sock \
            goharbor/prepare:v${harbor.version} prepare --with-trivy --conf /input/harbor.yml
          rm -rf "$scratch"
          # The Redis image runs as user 1001; Docker would create this folder for root only.
          install -d -m 0750 -o 1001 -g 0 ${harbor.redis_directory}
          docker network create ${harbor.network_name} >/dev/null 2>&1 || true
        ''}
      '';
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        WorkingDirectory = composeDir;
        Restart = "on-failure";
        RestartSec = 15;
        ExecStart = "${pkgs.docker-compose}/bin/docker-compose up -d";
        ExecStop = "${pkgs.docker-compose}/bin/docker-compose down";
      };
    };
  };

  assertions = [
    { assertion = host.address != null && host.mac != null; message = "${role} needs a static VM address and MAC."; }
  ];
}
