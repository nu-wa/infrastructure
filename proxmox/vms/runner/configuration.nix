{ lib, pkgs, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  r = infra.runner;
in
{
  imports = [ (import ../../nix/service-vm.nix { role = "runner"; }) ];

  # The runner's identity and registry login come from its SOPS file. They are copied, not
  # linked: job containers mount the folder, where a link into /run/secrets would be dangling.
  systemd.services.compose-runner = {
    path = [ pkgs.jq ];
    preStart = lib.mkAfter ''
      for secret in runner_file docker_config; do
        [ -s /run/secrets/$secret ] || { echo "$secret is empty in the runner's SOPS file" >&2; exit 1; }
      done
      install -d -m 0700 ${r.data_directory} ${r.cache_directory} ${r.docker_auth_directory}
      umask 077
      jq --arg address "https://forge.${infra.public_domain}" '.address = $address' \
        /run/secrets/runner_file > ${r.data_directory}/.runner
      install -m 0400 /run/secrets/docker_config ${r.docker_auth_directory}/config.json
    '';
  };

  # Job images pile up otherwise. Only what no container has used for a week goes; volumes stay.
  virtualisation.docker.autoPrune = {
    enable = true;
    dates = "weekly";
    flags = [ "--all" "--filter" "until=168h" ];
  };

  # A cancelled job cannot remove the containers its tests started, and they keep running. None can
  # belong to a live job once it is older than the runner's timeout (compose.nix: 3h).
  systemd.services.remove-test-leftovers = {
    path = [ pkgs.docker pkgs.coreutils ];
    serviceConfig.Type = "oneshot";
    script = ''
      oldest=$(($(date +%s) - 4 * 3600))
      for id in $(docker ps --all --quiet --filter label=org.testcontainers.managed-by=testcontainers); do
        created=$(date -d "$(docker inspect --format '{{.Created}}' "$id")" +%s) || continue
        if [ "$created" -lt "$oldest" ]; then docker rm --force --volumes "$id"; fi
      done
    '';
  };
  systemd.timers.remove-test-leftovers = {
    wantedBy = [ "timers.target" ];
    timerConfig = { OnBootSec = "10m"; OnUnitActiveSec = "30m"; };
  };

  # Job containers reach this VM for the Actions cache (8089, 8090) and for the containers their
  # tests start: Docker publishes those on random or per-job ports of this host, and for traffic
  # arriving from the job networks — docker0 and the per-job bridges (br-*), the interfaces the
  # runner's per-job networks get (compose.nix leaves container.network empty). Jobs hold the
  # Docker socket, so this gives them nothing they do not already have. The low ports, SSH among
  # them, stay closed.
  networking.firewall.extraInputRules = ''
    iifname { "docker0", "br-*" } tcp dport 1024-65535 accept
  '';
}
