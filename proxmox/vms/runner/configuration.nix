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

  # Job images and build cache pile up otherwise. The CI images are rebuilt every few days, and a
  # weekly prune that kept a week of them found five copies of each (14 GB apiece): the disk was 93%
  # full. So every 15 minutes this keeps only the newest image of each repository, and when the disk
  # passes 80% it drops everything that no container uses. Volumes stay. A job that needs an image that
  # is gone pulls it again from Harbor. The one risk is a prune between a job's pull and the start of
  # its container, which only the 80% step can hit; the job fails with "no such image" and a re-run
  # works.
  systemd.services.docker-keep-lean = {
    path = [ pkgs.docker pkgs.coreutils pkgs.gawk pkgs.gnugrep ];
    serviceConfig.Type = "oneshot";
    script = ''
      used() { df --output=pcent / | tail -1 | tr -dc 0-9; }
      docker container prune -f --filter until=1h > /dev/null
      # Untagged: what a newer build of the same tag replaced.
      docker image prune -f > /dev/null
      # Older tags of the same image. An image that a container uses cannot be removed, and stays.
      docker image ls --format '{{.Repository}} {{.Tag}}' | grep -v '<none>' | while read -r repo tag; do
        printf '%s %s %s\n' "$repo" "$(docker image inspect --format '{{.Created}}' "$repo:$tag")" "$tag"
      done | sort -k1,1 -k2,2r | awk '$1 == last { print $1 ":" $3 } { last = $1 }' | while read -r ref; do
        docker rmi "$ref" > /dev/null 2>&1 || true
      done
      docker builder prune -f --filter until=24h > /dev/null
      if [ "$(used)" -ge 80 ]; then
        echo "disk at $(used)%: removing every unused image and all build cache"
        docker image prune -a -f > /dev/null
        docker builder prune -a -f > /dev/null
      fi
      echo "disk at $(used)% after the cleanup"
    '';
  };
  systemd.timers.docker-keep-lean = {
    wantedBy = [ "timers.target" ];
    timerConfig = { OnBootSec = "5m"; OnUnitActiveSec = "15m"; };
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
