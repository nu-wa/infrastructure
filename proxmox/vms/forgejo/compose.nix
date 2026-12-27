{ pkgs, settings ? builtins.fromJSON (builtins.readFile ../../generated/configuration.json) }:
let
  f = settings.forgejo;
  database = builtins.head (pkgs.lib.splitString "/" settings.vms.database.address);
  yaml = pkgs.formats.yaml { };
  compose = {
    services = {
      forgejo = {
        image = f.image;
        container_name = "forgejo";
        user = "1000:1000";
        restart = "always";
        env_file = [ f.environment_file ];
        environment = {
          USER_UID = "1000";
          USER_GID = "1000";
          # The look: theme/build.py makes the files in custom/public. Not in the data, where Docker
          # would create the folders as root. app.ini stays in the data.
          FORGEJO_CUSTOM = "/custom";
          FORGEJO__database__DB_TYPE = "postgres";
          FORGEJO__database__HOST = "${database}:5432";
          FORGEJO__database__NAME = "forgejo";
          FORGEJO__database__USER = "forgejo";
          # Shown in clone addresses; the name the router's DNS knows.
          FORGEJO__server__DOMAIN = "forge.${settings.public_domain}";
          FORGEJO__server__SSH_DOMAIN = "forge.${settings.public_domain}";
          FORGEJO__server__ROOT_URL = "https://forge.${settings.public_domain}/";
          FORGEJO__security__REVERSE_PROXY_TRUSTED_PROXIES = "${settings.caddy.address}/32,127.0.0.1";
          FORGEJO__security__REVERSE_PROXY_REAL_IP_HEADER = "X-Real-Ip";
          FORGEJO__REPOSITORY__ENABLE_PUSH_CREATE_USER = "true";
          FORGEJO__REPOSITORY__ENABLE_PUSH_CREATE_ORG = "true";
          FORGEJO__OTHER__SHOW_FOOTER_VERSION = "false";
          FORGEJO__OTHER__ENABLE_FEED = "false";
          FORGEJO__OTHER__ENABLE_SITEMAP = "false";
          # /metrics for the cluster. It has no password: Caddy refuses the path (vms/caddy).
          FORGEJO__metrics__ENABLED = "true";
          FORGEJO__SERVICE__ENABLE_SWAGGER = "false";
          FORGEJO__SERVICE__REQUIRE_SIGNIN_VIEW = "true";
          FORGEJO__UI__EXPLORE__DISABLE_USERS_PAGE = "true";
          FORGEJO__UI__EXPLORE__DISABLE_ORGANIZATIONS_PAGE = "true";
          FORGEJO__UI__EXPLORE__DISABLE_CODE_PAGE = "true";
          FORGEJO__SERVICE__DISABLE_REGISTRATION = "true";
          # Nobody can register by hand. Whoever Authentik lets in gets an account at the first login.
          # An account that already has that name or email is linked once its password is entered.
          FORGEJO__SERVICE__REGISTER_MANUAL_CONFIRM = "false";
          FORGEJO__oauth2_client__ENABLE_AUTO_REGISTRATION = "true";
          FORGEJO__oauth2_client__ACCOUNT_LINKING = "login";
        };
        volumes = [ "${f.data_directory}:/var/lib/gitea" "/etc/localtime:/etc/localtime:ro" "${f.compose_directory}/custom:/custom:ro" ];
        ports = [ "${f.bind_address}:${toString f.http_port}:3000" "${f.bind_address}:${toString f.ssh_port}:2222" ];
        networks = [ "forgejo" ];
      };
    };
    networks.forgejo = { };
  };
in
{
  inherit compose;
  package = pkgs.runCommand "forgejo-compose" { } ''
    mkdir -p "$out"
    cp ${yaml.generate "docker-compose.yml" compose} "$out/docker-compose.yml"
    cp -r ${./custom} "$out/custom"
  '';
}
