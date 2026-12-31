{ pkgs, settings ? builtins.fromJSON (builtins.readFile ../../generated/configuration.json) }:
let
  r = settings.runner;
  address = builtins.head (pkgs.lib.splitString "/" settings.vms.runner.address);
  yaml = pkgs.formats.yaml { };
  # Same settings as the old server's config.yaml, with the new paths and address.
  config = {
    log = { level = "info"; job_level = "info"; };
    runner = {
      file = "${r.data_directory}/.runner";
      capacity = 4;
      timeout = "3h";
      envs.DOCKER_CONFIG = "/docker-auth";
      labels = [
        "docker:docker://ghcr.io/catthehacker/ubuntu:act-latest"
        "kind:docker://ghcr.io/catthehacker/ubuntu:act-latest"
        # No image of its own: a job with this label must name one in `container:`.
        "cocaine"
      ];
    };
    container = {
      # Empty: the runner creates a network per job, so the job and its service containers share
      # it and Docker's DNS answers service names. "bridge" put jobs on the default bridge, where
      # names resolve through the host's DNS instead — a service called `postgres` reached an
      # internal VM rather than its service container.
      network = "";
      docker_host = "unix:///run/docker.sock";
      force_pull = true;
      privileged = true;
      valid_volumes = [ "/run/docker.sock" r.docker_auth_directory ];
      options = "-v ${r.docker_auth_directory}:/docker-auth:ro";
    };
    # Jobs reach the cache on the VM's address (firewall: configuration.nix).
    cache = {
      enabled = true;
      dir = r.cache_directory;
      host = address;
      port = 8089;
      proxy_port = 8090;
    };
  };
  compose = {
    services.runner = {
      image = r.image;
      container_name = settings.vms.runner.name;
      restart = "always";
      # The image's own user cannot open the Docker socket.
      user = "0:0";
      network_mode = "host";
      env_file = [ r.environment_file ];
      command = [ "forgejo-runner" "daemon" "--config" "/etc/forgejo-runner/config.yaml" ];
      volumes = [
        "/run/docker.sock:/run/docker.sock"
        "${r.config_file}:/etc/forgejo-runner/config.yaml:ro"
        "${r.data_directory}:${r.data_directory}"
        "${r.cache_directory}:${r.cache_directory}"
        "${r.docker_auth_directory}:/docker-auth:ro"
      ];
      environment = {
        DOCKER_HOST = "unix:///run/docker.sock";
        DOCKER_CONFIG = "/docker-auth";
      };
    };
  };
in
{
  inherit compose config;
  package = pkgs.runCommand "runner-compose" { } ''
    mkdir -p "$out"
    cp ${yaml.generate "docker-compose.yml" compose} "$out/docker-compose.yml"
    cp ${yaml.generate "config.yaml" config} "$out/config.yaml"
  '';
}
