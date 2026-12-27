{ pkgs
, settings ? (builtins.fromJSON (builtins.readFile ../../generated/configuration.json)).harbor
, databaseAddress ? (builtins.fromJSON (builtins.readFile ../../generated/configuration.json)).vms.database.address
}:
let
  h = settings;
  database = builtins.head (pkgs.lib.splitString "/" databaseAddress);
  common = "${h.compose_directory}/common/config";
  yaml = pkgs.formats.yaml { };
  mount = source: target: "${source}:${target}";
  # Docker must not start these by itself after a boot: their configuration is rebuilt in
  # memory first, then the compose unit starts them.
  restart = "on-failure";
  trust = mount "${common}/shared/trust-certificates" "/harbor_cust_cert";
  # To the journal, which is shipped to the cluster, instead of Harbor's own syslog container.
  logging = tag: { driver = "journald"; options = { inherit tag; }; };
  service = image: name: extra: {
    image = "goharbor/${image}:v${h.version}";
    container_name = name;
    inherit restart;
    cap_drop = [ "ALL" ];
    cap_add = [ "CHOWN" "SETGID" "SETUID" ];
    logging = logging name;
  } // extra;
  compose = {
    services = {
      redis = {
        image = h.redis_image;
        container_name = "harbor-redis";
        inherit restart;
        env_file = [ "${h.compose_directory}/.env.redis" ];
        volumes = [ (mount h.redis_directory "/bitnami/redis/data") ];
      };
      registry = service "registry-photon" "registry" {
        volumes = [
          (mount "${h.data_directory}/registry" "/storage")
          (mount "${common}/registry" "/etc/registry")
          (mount "${h.data_directory}/secret/registry/root.crt" "/etc/registry/root.crt:ro")
          trust
        ];
      };
      registryctl = service "harbor-registryctl" "registryctl" {
        env_file = [ "${common}/registryctl/env" ];
        volumes = [
          (mount "${h.data_directory}/registry" "/storage")
          (mount "${common}/registry" "/etc/registry")
          (mount "${common}/registryctl/config.yml" "/etc/registryctl/config.yml:ro")
          trust
        ];
      };
      core = service "harbor-core" "harbor-core" {
        cap_add = [ "SETGID" "SETUID" ];
        depends_on = [ "registry" "redis" ];
        env_file = [ "${common}/core/env" ];
        volumes = [
          (mount "${h.data_directory}/ca_download" "/etc/core/ca")
          (mount h.data_directory "/data")
          (mount "${common}/core/certificates" "/etc/core/certificates")
          (mount "${common}/core/app.conf" "/etc/core/app.conf:ro")
          (mount "${h.data_directory}/secret/core/private_key.pem" "/etc/core/private_key.pem:ro")
          (mount "${h.data_directory}/secret/keys/secretkey" "/etc/core/key:ro")
          trust
        ];
      };
      portal = service "harbor-portal" "harbor-portal" {
        cap_add = [ "CHOWN" "SETGID" "SETUID" "NET_BIND_SERVICE" ];
        volumes = [ (mount "${common}/portal/nginx.conf" "/etc/nginx/nginx.conf:ro") ];
      };
      jobservice = service "harbor-jobservice" "harbor-jobservice" {
        depends_on = [ "core" "redis" ];
        env_file = [ "${common}/jobservice/env" ];
        volumes = [
          (mount "${h.data_directory}/job_logs" "/var/log/jobs")
          (mount "${common}/jobservice/config.yml" "/etc/jobservice/config.yml:ro")
          trust
        ];
      };
      proxy = service "nginx-photon" "nginx" {
        cap_add = [ "CHOWN" "SETGID" "SETUID" "NET_BIND_SERVICE" ];
        depends_on = [ "registry" "core" "portal" ];
        volumes = [
          (mount "${common}/nginx" "/etc/nginx")
          # Harbor's place for own locations: harbor.http.*.conf. theme/build.py makes the other files.
          (mount "${h.compose_directory}/theme" "/etc/nginx/conf.d:ro")
          trust
        ];
        # 9090: metrics, for the cluster only (nix/metrics-ports.nix).
        ports = [ "${h.bind_address}:${toString h.http_port}:8080" "${h.bind_address}:9090:9090" ];
      };
      exporter = service "harbor-exporter" "harbor-exporter" {
        depends_on = [ "core" ];
        env_file = [ "${common}/exporter/env" ];
        volumes = [ trust ];
      };
      trivy-adapter = service "trivy-adapter-photon" "trivy-adapter" {
        cap_add = [ ];
        depends_on = [ "redis" ];
        env_file = [ "${common}/trivy-adapter/env" ];
        volumes = [
          (mount "${h.data_directory}/trivy-adapter/trivy" "/home/scanner/.cache/trivy")
          (mount "${h.data_directory}/trivy-adapter/reports" "/home/scanner/.cache/reports")
          trust
        ];
      };
    };
    networks.default = { name = h.network_name; external = true; };
  };
  harborConfig = {
    hostname = h.hostname;
    http.port = h.http_port;
    external_url = "https://${h.hostname}";
    harbor_admin_password = "\${HARBOR_ADMIN_PASSWORD}";
    data_volume = h.data_directory;
    _version = "${pkgs.lib.versions.majorMinor h.version}.0";
    external_database.harbor = {
      host = database;
      port = 5432;
      db_name = "registry";
      username = "harbor";
      password = "\${POSTGRESQL_PASSWORD}";
      ssl_mode = "disable";
      max_idle_conns = 2;
      max_open_conns = 50;
    };
    external_redis = {
      host = "redis:6379";
      password = "\${REDIS_PASSWORD}";
      tlsOptions = { enable = false; rootCA = ""; };
      registry_db_index = 1;
      jobservice_db_index = 2;
      trivy_db_index = 5;
      idle_timeout_seconds = 30;
    };
    trivy = {
      ignore_unfixed = false;
      skip_update = false;
      skip_java_db_update = false;
      offline_scan = false;
      security_check = "vuln";
      insecure = false;
      timeout = "5m0s";
    };
    jobservice = {
      max_job_workers = h.job_workers;
      max_job_duration_hours = 24;
      job_loggers = [ "STD_OUTPUT" "FILE" ];
      logger_sweeper_duration = 1;
    };
    notification = { webhook_job_max_retry = 3; webhook_job_http_client_timeout = 3; };
    log = {
      level = "info";
      local = { rotate_count = 50; rotate_size = "200M"; location = h.log_directory; };
    };
    proxy = { http_proxy = ""; https_proxy = ""; no_proxy = ""; components = [ "core" "jobservice" "trivy" ]; };
    metric = { enabled = true; port = 9090; path = "/metrics"; };
    upload_purging = { enabled = true; age = "168h"; interval = "24h"; dryrun = false; };
    cache = { enabled = false; expire_hours = 24; };
  };
in
{
  inherit compose harborConfig;
  package = pkgs.runCommand "harbor-compose" { } ''
    mkdir -p "$out"
    cp ${yaml.generate "docker-compose.yml" compose} "$out/docker-compose.yml"
    cp ${yaml.generate "harbor.yml.template" harborConfig} "$out/harbor.yml.template"
    cp -r ${./theme} "$out/theme"
  '';
}
