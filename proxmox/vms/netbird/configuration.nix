{ lib, pkgs, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  n = infra.netbird;
  ip = address: builtins.head (lib.splitString "/" address);
  network = infra.networks.${n.network};
  server = (pkgs.formats.json { }).generate "netbird.json" {
    server = {
      listenAddress = ":${toString n.http_port}";
      exposedAddress = "https://${n.hostname}:443";
      stunPorts = [ n.stun_port ];
      dataDir = "/var/lib/netbird/";
      logLevel = "info";
      logFile = "console";
      disableAnonymousMetrics = true;
      disableGeoliteUpdate = true;
      tls.letsencrypt.enabled = false;
      auth = {
        issuer = "https://${n.hostname}/oauth2";
        localAuthDisabled = !(n.email_login_enabled or true);
        signKeyRefreshEnabled = true;
        dashboardRedirectURIs = [ "https://${n.hostname}/nb-auth" "https://${n.hostname}/nb-silent-auth" ];
        cliRedirectURIs = [ "http://localhost:53000/" ];
        dashboardPostLogoutRedirectURIs = [ "https://${n.hostname}/" ];
      };
      store.engine = "sqlite";
    };
  };
  # The look (theme/README.md), added on the way to the browser: the image stays as it is. These lines join
  # the image's own "http" block, so nothing here repeats its configuration. The light that follows the
  # mouse is only for pages with the sky: on the others it would draw unseen.
  theme = pkgs.writeText "theme.conf" ''
    map $request_uri $glow {
      ~^/(error|install|invite|setup|nb-auth\?error=) '<script defer src="/theme/glow.js"></script>';
    }
    sub_filter '</head>' '<link rel="stylesheet" href="/theme/netbird.css">$glow</head>';
  '';
in {
  imports = [ ../../nix/image.nix (import ../../nix/access.nix { role = "netbird"; }) ];
  networking.hostName = n.name;
  networking.domain = infra.internal_domain;
  networking.useDHCP = false;
  networking.useNetworkd = true;
  networking.nameservers = [ (ip network.address) ];
  services.resolved.enable = false;
  time.timeZone = infra.timezone;
  system.stateVersion = "26.05";
  systemd.network.links."10-technical" = { matchConfig.MACAddress = n.mac; linkConfig.Name = "technical"; };
  systemd.network.networks."20-technical" = {
    matchConfig.Name = "technical";
    address = [ n.address ];
    routes = [ { Gateway = ip network.address; } ];
    networkConfig = { DHCP = "no"; IPv6AcceptRA = false; LinkLocalAddressing = "no"; };
  };
  networking.nftables.enable = true;
  networking.firewall.extraInputRules = ''
    iifname "technical" ip saddr ${ip infra.workstation.address} tcp dport 22 accept
    iifname "technical" ip saddr ${ip network.address} tcp dport 22 accept
    iifname "technical" ip saddr ${infra.caddy.address} tcp dport { ${toString n.http_port}, ${toString n.dashboard_port} } accept
    iifname "technical" udp dport ${toString n.stun_port} accept
  '';
  virtualisation.oci-containers = {
    backend = "podman";
    containers.netbird-server = {
      image = n.server_image;
      cmd = [ "--config" "/etc/netbird/config.yaml" ];
      environmentFiles = [ n.environment_file ];
      environment.SSL_CERT_FILE = "/etc/ssl/certs/ca-certificates.crt";
      ports = [ "${ip n.address}:${toString n.http_port}:${toString n.http_port}" "${ip n.address}:${toString n.stun_port}:${toString n.stun_port}/udp" ];
      volumes = [ "/run/netbird-config/config.yaml:/etc/netbird/config.yaml:ro" "/var/lib/netbird/data:/var/lib/netbird"
        "/etc/ssl/certs/ca-certificates.crt:/etc/ssl/certs/ca-certificates.crt:ro" ];
    };
    containers.netbird-dashboard = {
      image = n.dashboard_image;
      ports = [ "${ip n.address}:${toString n.dashboard_port}:80" ];
      volumes = [ "${theme}:/etc/nginx/http.d/theme.conf:ro" "${./theme}:/usr/share/nginx/html/theme:ro" ];
      environment = {
        NETBIRD_MGMT_API_ENDPOINT = "https://${n.hostname}";
        NETBIRD_MGMT_GRPC_API_ENDPOINT = "https://${n.hostname}";
        AUTH_AUDIENCE = "netbird-dashboard";
        AUTH_CLIENT_ID = "netbird-dashboard";
        AUTH_CLIENT_SECRET = "";
        AUTH_AUTHORITY = "https://${n.hostname}/oauth2";
        USE_AUTH0 = "false";
        AUTH_SUPPORTED_SCOPES = "openid profile email groups";
        AUTH_REDIRECT_URI = "/nb-auth";
        AUTH_SILENT_REDIRECT_URI = "/nb-silent-auth";
        NGINX_SSL_PORT = "443";
        LETSENCRYPT_DOMAIN = "none";
      };
    };
  };
  systemd.services.podman-netbird-server.unitConfig.ConditionPathExists = n.activation_file;
  # The relay secret and store key must be inside config.yaml, which must not be in the
  # world-readable Nix store: render it into memory at start. JSON is valid YAML.
  systemd.services.podman-netbird-server.preStart = lib.mkBefore ''
    umask 077
    mkdir -p /run/netbird-config
    set -a; . ${n.environment_file}; set +a
    ${pkgs.jq}/bin/jq '.server.authSecret = env.NB_AUTH_SECRET | .server.store.encryptionKey = env.NB_STORE_ENCRYPTION_KEY' \
      ${server} > /run/netbird-config/config.yaml
  '';
  systemd.services.podman-netbird-dashboard.unitConfig.ConditionPathExists = n.activation_file;
  systemd.tmpfiles.rules = [ "d /var/lib/netbird 0700 root root -" "d /var/lib/netbird/data 0700 root root -" ];
  environment.systemPackages = [ pkgs.curl pkgs.jq ];
  nix.settings.experimental-features = [ "nix-command" "flakes" ];
}
