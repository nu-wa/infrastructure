{ config, lib, pkgs, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  p = import ./parameters.nix;
  address = builtins.head (lib.splitString "/" infra.authentik.address);
  database = builtins.head (lib.splitString "/" infra.vms.database.address);
  theme = import ./theme.nix { inherit pkgs; };
  mediaDirectory = (infra.apps.media_directory or null) != null;
  mail = infra.authentik.email or null;
  mailDirectory = (infra.apps.mail_directory or null) != null;
  container = command: {
    image = p.image;
    cmd = [ command ];
    extraOptions = [ "--network=host" "--shm-size=512m" ];
    environment = {
      AUTHENTIK_POSTGRESQL__HOST = database;
      AUTHENTIK_POSTGRESQL__PORT = "5432";
      AUTHENTIK_POSTGRESQL__NAME = "authentik";
      AUTHENTIK_POSTGRESQL__USER = "authentik";
      AUTHENTIK_POSTGRESQL__PASSWORD = "file:///run/authentik-secrets/database-password";
      AUTHENTIK_SECRET_KEY = "file:///run/authentik-secrets/secret-key";
      # From 2026.5 the worker opens this port too, on the same network as the server.
      AUTHENTIK_LISTEN__HTTP =
        if command == "worker" then "127.0.0.1:9001" else "${address}:${toString infra.authentik.http_port}";
      AUTHENTIK_LISTEN__HTTPS = "";
      # Required from 2026.11.
      AUTHENTIK_WEB__BASE_URL = "https://${infra.authentik.public_hostname}";
      AUTHENTIK_LISTEN__METRICS = "${address}:${toString (if command == "worker" then infra.authentik.worker_metrics_port else infra.authentik.server_metrics_port)}";
      # Bare addresses, comma-separated: from 2026.5 a JSON list stops the worker.
      AUTHENTIK_LISTEN__TRUSTED_PROXY_CIDRS = "${infra.caddy.address}/32";
      AUTHENTIK_OUTPOSTS__DISCOVER = "false";
      AUTHENTIK_LOG_LEVEL = "info";
      AUTHENTIK_ERROR_REPORTING__ENABLED = "false";
      AUTHENTIK_DISABLE_STARTUP_ANALYTICS = "true";
      AUTHENTIK_DISABLE_UPDATE_CHECK = "true";
      AUTHENTIK_AVATARS = "none";
    } // lib.optionalAttrs (mail != null) {
      AUTHENTIK_EMAIL__HOST = mail.host;
      AUTHENTIK_EMAIL__PORT = toString mail.port;
      AUTHENTIK_EMAIL__USERNAME = mail.username;
      AUTHENTIK_EMAIL__PASSWORD = "file:///run/authentik-secrets/smtp-password";
      AUTHENTIK_EMAIL__FROM = mail.from;
      # 465 is TLS from the start, anything else upgrades with STARTTLS.
      AUTHENTIK_EMAIL__USE_SSL = lib.boolToString (mail.port == 465);
      AUTHENTIK_EMAIL__USE_TLS = lib.boolToString (mail.port != 465);
    } // {
      INFRA_LDAP_BASE_DN = infra.access.ldap.base_dn;
      INFRA_LDAP_BIND_USERNAME = builtins.head (builtins.match "cn=([^,]+),.*" infra.access.ldap.bind_dn);
      INFRA_LDAP_LOGIN_GROUP = infra.access.ldap.login_group;
      INFRA_LDAP_PROVIDER_NAME = infra.access.ldap.provider_name;
      INFRA_LDAP_OUTPOST_NAME = infra.access.ldap.outpost_name;
    };
    environmentFiles = lib.optionals (command == "worker") ([ infra.identity.blueprint_environment_file ]
      ++ lib.optional (config.sops.secrets ? bootstrap_env) config.sops.secrets.bootstrap_env.path
      ++ lib.optional (config.sops.secrets ? mail_env) config.sops.secrets.mail_env.path);
    volumes = [
      "/var/lib/authentik/data:/data"
      "${./templates}:/templates:ro"
      "/run/secrets/authentik-db-password:/run/authentik-secrets/database-password:ro"
      "/run/secrets/authentik-secret-key:/run/authentik-secrets/secret-key:ro"
    ] ++ lib.optionals (mail != null) [
      "/run/secrets/authentik-smtp-password:/run/authentik-secrets/smtp-password:ro"
    ] ++ lib.optionals (command == "server") [
      "${./theme}:/web/dist/theme:ro"
    ] ++ lib.optionals (command == "worker") [
      "${theme.blueprint}:/blueprints/identity/theme.yaml:ro"
      "${./blueprints}:/blueprints/infrastructure:ro"
      "${import ./invitations.nix { inherit pkgs; settings = infra; }}:/blueprints/identity/invitations.yaml:ro"
      "${import ./oidc.nix { inherit pkgs; settings = infra; }}:/blueprints/identity/oidc.yaml:ro"
    ] ++ lib.optionals (command == "worker" && mailDirectory) [
      "${import ./mail-directory.nix { inherit pkgs; settings = infra; }}:/blueprints/identity/mail-directory.yaml:ro"
    ] ++ lib.optionals (command == "worker" && mediaDirectory) [
      "${import ./media-directory.nix { inherit pkgs; settings = infra; }}:/blueprints/identity/media-directory.yaml:ro"
    ];
    user = "${toString infra.authentik.service_uid}:${toString infra.authentik.service_gid}";
  };
  gatedService = {
    after = [ "network-online.target" ];
    wants = [ "network-online.target" ];
    unitConfig.ConditionPathExists = [ p.restoreApprovalFile "/run/secrets/authentik-db-password" "/run/secrets/authentik-secret-key" ];
  };
in
{
  users.groups.authentik.gid = infra.authentik.service_gid;
  users.users.authentik = { isSystemUser = true; uid = infra.authentik.service_uid; group = "authentik"; };
  virtualisation.oci-containers = {
    backend = "podman";
    containers = {
      authentik-server = container "server";
      authentik-worker = container "worker";
      authentik-ldap = {
        image = builtins.replaceStrings [ "/server:" ] [ "/ldap:" ] p.image;
        user = "0:0";
        extraOptions = [ "--network=host" "--cap-drop=ALL" "--cap-add=NET_BIND_SERVICE" "--security-opt=no-new-privileges" ];
        environmentFiles = [ infra.authentik.ldap_outpost_environment_file ];
        environment = {
          AUTHENTIK_HOST = "http://${address}:${toString infra.authentik.http_port}";
          AUTHENTIK_INSECURE = "false";
          AUTHENTIK_LISTEN__LDAP = "${address}:${toString infra.authentik.ldap_port}";
          AUTHENTIK_LISTEN__LDAPS = "";
          AUTHENTIK_LISTEN__METRICS = "127.0.0.1:${toString infra.authentik.ldap_metrics_port}";
        };
      };
    };
  };
  systemd.services.podman-authentik-server = gatedService;
  systemd.services.podman-authentik-worker = gatedService;
  systemd.services.podman-authentik-ldap = gatedService // {
    after = gatedService.after ++ [ "podman-authentik-server.service" ];
    requires = [ "podman-authentik-server.service" ];
    # The outpost token only exists after Authentik issues it.
    unitConfig = gatedService.unitConfig // { ConditionFileNotEmpty = infra.authentik.ldap_outpost_environment_file; };
  };

  # On a new installation the worker can reach this file before Authentik's own default flows
  # exist, and then only retries an hour later. Without it nobody can sign in anywhere.
  systemd.services.authentik-identity = {
    description = "Apply the infrastructure sign-in configuration to Authentik";
    wantedBy = [ "multi-user.target" ];
    after = [ "podman-authentik-worker.service" ];
    partOf = [ "podman-authentik-worker.service" ];
    inherit (gatedService) unitConfig;
    path = [ pkgs.podman pkgs.coreutils pkgs.gnugrep ];
    script = ''
      for blueprint in identity/oidc.yaml identity/invitations.yaml ${lib.optionalString (mediaDirectory || mailDirectory) "infrastructure/linux-ldap.yaml"} ${lib.optionalString mailDirectory "identity/mail-directory.yaml"} ${lib.optionalString mediaDirectory "identity/media-directory.yaml"}; do
        until output=$(timeout 120 podman exec authentik-worker ak apply_blueprint "$blueprint" 2>&1); do
          echo "$blueprint is not accepted yet: $(grep -A3 -m1 invalid <<<"$output" | cut -c1-400)"
          sleep 10
        done
        echo "$blueprint applied."
      done
      # Again, now that every default flow exists. Only the look depends on it.
      timeout 120 podman exec authentik-worker ak apply_blueprint identity/theme.yaml >/dev/null 2>&1 || echo "The theme is not applied."
    '';
    serviceConfig = { Type = "exec"; Restart = "on-failure"; };
  };

  systemd.tmpfiles.rules = [
    "d /var/lib/authentik 0750 root root -"
    "d /var/lib/authentik/data 0750 authentik authentik -"
    "d /var/lib/authentik/templates 0750 authentik authentik -"
  ];
}
