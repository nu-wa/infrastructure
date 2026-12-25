{ pkgs, settings ? builtins.fromJSON (builtins.readFile ../../generated/configuration.json) }:
let
  g = settings.garage;
  address = builtins.head (pkgs.lib.splitString "/" settings.vms.garage.address);
  yaml = pkgs.formats.yaml { };
  compose = {
    services.garage = {
      image = g.image;
      container_name = settings.vms.garage.name;
      restart = "unless-stopped";
      # The image's default command is `/garage server`; overriding it with `server` fails to start.
      volumes = [
        "${g.config_file}:/etc/garage.toml:ro"
        "${g.data_directory}:/var/lib/garage"
      ];
      ports = [
        "${address}:${toString g.s3_port}:${toString g.s3_port}"
        "${address}:${toString g.web_port}:${toString g.web_port}"
        # Metrics and the admin API, both behind tokens; only the cluster gets here (nix/monitoring.nix).
        "${address}:3903:3903"
      ];
    };
  };
in
{
  inherit compose;
  package = pkgs.runCommand "garage-compose" { } ''
    mkdir -p "$out"
    cp ${yaml.generate "docker-compose.yml" compose} "$out/docker-compose.yml"
  '';
}
