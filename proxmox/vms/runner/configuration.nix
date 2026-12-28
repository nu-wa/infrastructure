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

  # Job containers reach this VM for the Actions cache (8089, 8090) and for the containers their
  # tests start: Docker publishes those on random or per-job ports of this host, and for traffic from
  # docker0 that goes through the input chain. Jobs hold the Docker socket, so this gives them nothing
  # they do not already have. The low ports, SSH among them, stay closed.
  networking.firewall.extraInputRules = ''
    iifname "docker0" tcp dport 1024-65535 accept
  '';
}
