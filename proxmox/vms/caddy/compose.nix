{ pkgs, settings ? builtins.fromJSON (builtins.readFile ../../generated/configuration.json) }:
let
  c = settings.caddy;
  n = settings.netbird;
  lab = settings.lab or { };
  localTls = lab.local_tls_enabled or false;
  tlsDirective = if localTls then "tls internal" else "import ovh_tls";
  ldap = settings.access.ldap;
  authentikTheme = import ../authentik/theme.nix { inherit pkgs; };
  ip = address: builtins.head (lib.splitString "/" address);
  # Only when sites and VMs share one domain can a site's name clash with a VM's.
  routeLabel = name:
    if settings.public_domain == settings.internal_domain && builtins.hasAttr name settings.vms then "${name}-proxy" else name;
  inherit (pkgs) lib;
  yaml = pkgs.formats.yaml { };
  tcpRoutes = c.tcp_routes;
  mainRoutes = lib.filterAttrs (_: route: route.listener == null) c.http_routes;
  singleRoutes = lib.filterAttrs (name: _: !(lib.hasInfix "." name)) mainRoutes;
  nestedRoutes = lib.filterAttrs (name: _: lib.hasInfix "." name) mainRoutes;
  listenerRoutes = lib.filterAttrs (_: route: route.listener != null) c.http_routes;
  # NetBird can only tell groups apart by address and port, so sites for a different audience
  # get their own address on this VM. Docker maps <address>:443 to a container port of its own;
  # Caddy serves only that audience's sites on it, whatever host name a client asks for.
  extraListeners = c.listeners;
  containerPort = lib.listToAttrs (lib.imap0 (index: name: lib.nameValuePair name (toString (8443 + index)))
    (builtins.attrNames extraListeners));
  indentRest = width: text: builtins.replaceStrings [ "\n" ] [ "\n${lib.concatStrings (builtins.genList (_: " ") width)}" ] text;
  proxy = route: ''
    # Apps' metrics are for the cluster, which asks them directly.
    respond /metrics 403
    reverse_proxy ${route.upstream} {
      header_up X-Real-IP {remote_host}
      ${lib.optionalString route.stream "flush_interval -1"}
      ${lib.optionalString ((route.tls or null) != null) (indentRest 2 ''
        transport http {
          tls_server_name ${route.tls.server_name}
          tls_trust_pool inline {
            trust_der ${route.tls.authority}
          }
        }'')}
    }
  '';
  # Who may open a site: every private address, or only the ones the route lists.
  access = route: if (route.sources or null) == null then "import private_only" else ''
    @outside not remote_ip ${lib.concatStringsSep " " route.sources}
    handle @outside {
      respond 403
    }'';
  caddyfile = ''
    {
      http_port ${toString c.http_port}
      https_port ${toString c.https_port}
      log {
        format console
      }
      # NetBird's signal and management connections are gRPC streams on which the client
      # is mostly silent. Caddy 2.11 cuts such a request after a minute, and only this
      # global setting turns that off. It also drops the idle limit for slow uploads.
      servers {
        timeouts {
          read_body_idle -1s
        }
      }
      ${indentRest 2 (lib.concatMapStringsSep "\n" (port: ''
        servers :${port} {
          # No HTTP/3: only TCP is published on these addresses.
          protocols h1 h2
          timeouts {
            read_body_idle -1s
          }
        }
      '') (builtins.attrValues containerPort))}
      metrics {
        per_host
      }
      layer4 {
        :${toString ldap.port} {
          @authentik_ldaps {
            remote_ip ${lib.concatStringsSep " " c.private_sources}
            tls sni ${settings.authentik.public_hostname}
          }
          route @authentik_ldaps {
            tls {
              handshake_timeout 10s
            }
            proxy ${ip settings.authentik.address}:${toString settings.authentik.ldap_port}
          }
          route {
            close
          }
        }
        ${indentRest 4 (lib.concatStringsSep "\n" (lib.mapAttrsToList (port: upstreams: ''
          :${port} {
            route {
              proxy {
                lb_policy least_conn
                ${indentRest 6 (lib.concatMapStringsSep "\n" (upstream: "upstream ${upstream}") upstreams)}
              }
            }
          }
        '') tcpRoutes))}
      }
    }

    ${lib.optionalString (!localTls) ''
    (ovh_tls) {
      tls {
        dns ovh {
          endpoint {$OVH_ENDPOINT}
          application_key {$OVH_APPLICATION_KEY}
          application_secret {$OVH_APPLICATION_SECRET}
          consumer_key {$OVH_CONSUMER_KEY}
        }
        resolvers ${lib.concatStringsSep " " c.dns_resolvers}
      }
    }
    ''}

    (private_only) {
      @outside not remote_ip ${lib.concatStringsSep " " c.private_sources}
      # As a handle, and imported first: Caddy runs every handle before a plain respond, so in a
      # site that uses them a bare "respond @outside 403" would never be reached.
      handle @outside {
        respond 403
      }
    }

    # Who asked for what, for CrowdSec. Sign-in codes, tokens and keys are left out: the logs are
    # kept for a month.
    (access_log) {
      log {
        format filter {
          wrap json
          fields {
            request>uri query {
              ${lib.concatMapStringsSep "\n          " (name: "replace ${name} REDACTED")
                [ "code" "token" "access_token" "id_token" "refresh_token" "client_secret" "password" "key" "X-Amz-Signature" "X-Amz-Credential" "X-Amz-Security-Token" ]}
            }
            request>headers>X-Api-Key delete
            request>headers>X-Auth-Token delete
            request>headers>Private-Token delete
            request>headers>X-Amz-Security-Token delete
            request>headers>Referer delete
            resp_headers>Location delete
          }
        }
      }
    }

    (authentik) {
      reverse_proxy ${ip settings.authentik.address}:${toString settings.authentik.http_port}
    }

    (forgejo) {
      reverse_proxy ${ip settings.vms.forgejo.address}:${toString settings.forgejo.http_port}
    }

    (netbird) {
      @grpc header Content-Type application/grpc*
      handle @grpc {
        reverse_proxy h2c://${ip n.address}:${toString n.http_port}
      }
      @backend path /relay* /ws-proxy/* /api/* /oauth2/*
      handle @backend {
        reverse_proxy ${ip n.address}:${toString n.http_port}
      }
      handle {
        reverse_proxy ${ip n.address}:${toString n.dashboard_port}
      }
    }

    http://:9102 {
      metrics /metrics
    }

    https://${settings.authentik.public_hostname} {
      ${tlsDirective}
      import access_log
      # The light that follows the mouse on the login pages (vms/authentik/theme.nix) runs in this frame.
      # "sandbox" gives it an origin of its own: its script cannot read the login page, cookies or the API.
      handle ${authentikTheme.mouse} {
        header Content-Type text/html
        header Content-Security-Policy "sandbox allow-scripts; default-src 'none'; script-src https://${settings.authentik.public_hostname}/static/dist/theme/; frame-ancestors 'self'"
        respond `<!doctype html><title>Sky</title><script src="${authentikTheme.address "glow.js"}"></script>`
      }
      import authentik
    }

    https://${n.hostname} {
      ${tlsDirective}
      import access_log
      ${if n.public_access_enabled then "import netbird" else "respond 503"}
    }

    https://${n.name}-proxy.${settings.public_domain} {
      ${tlsDirective}
      import access_log
      import private_only
      import netbird
    }

    ${lib.concatStringsSep "\n" (lib.mapAttrsToList (name: route: ''
      ${routeLabel name}.${settings.public_domain} {
        ${tlsDirective}
        import private_only
        import access_log
        ${indentRest 2 (proxy route)}
        handle_errors {
          respond "{http.error.status_code}" {
            close
          }
        }
      }
    '') nestedRoutes)}

    ${lib.concatStringsSep "\n" (lib.mapAttrsToList (name: route: ''
      https://${routeLabel name}.${settings.public_domain}:${containerPort.${route.listener}} {
        ${tlsDirective}
        ${indentRest 2 (access route)}
        import access_log
        ${indentRest 2 (proxy route)}
      }
    '') listenerRoutes)}

    *.${settings.public_domain} {
      ${tlsDirective}
      import private_only
      import access_log
      ${indentRest 2 (lib.concatStringsSep "\n" (lib.mapAttrsToList (name: route: ''
        @${name} host ${routeLabel name}.${settings.public_domain}
        handle @${name} {
          ${indentRest 2 (proxy route)}
        }
      '') singleRoutes))}
      handle {
        respond 404
      }
    }
  '';
  buildArgs = {
    CADDY_VERSION = c.version;
    OVH_PLUGIN_REF = c.ovh_plugin_ref;
    LAYER4_PLUGIN_REF = c.layer4_plugin_ref;
  };
  # Compose only builds an image it does not have, so the name changes with what goes into it.
  imageTag = "${c.version}-${builtins.substring 0 12 (builtins.hashString "sha256"
    (builtins.toJSON buildArgs + builtins.readFile ./Dockerfile))}";
  compose = {
    services.caddy = {
      image = "localhost/infra-caddy:${imageTag}";
      build = {
        context = ".";
        args = buildArgs;
      };
      restart = "unless-stopped";
      ports = [
        "${c.address}:${toString c.http_port}:${toString c.http_port}"
        "${c.address}:${toString c.https_port}:${toString c.https_port}"
        "${c.address}:${toString c.https_port}:${toString c.https_port}/udp"
        "${c.address}:${toString ldap.port}:${toString ldap.port}"
      ] ++ map (port: "${c.address}:${port}:${port}") (builtins.attrNames tcpRoutes)
        ++ [ "${c.address}:9102:9102" ]
        ++ lib.mapAttrsToList (name: address: "${address}:${toString c.https_port}:${containerPort.${name}}") extraListeners;
      volumes = [
        "${c.compose_directory}/conf:/etc/caddy:ro"
        "${c.compose_directory}/site:/srv:ro"
        "caddy_data:/data"
        "caddy_config:/config"
      ];
    } // lib.optionalAttrs (!localTls) {
      env_file = [ "${c.compose_directory}/.env.ovh" ];
      environment.OVH_ENDPOINT = c.ovh_endpoint;
    };
    volumes = {
      caddy_data = { name = c.data_volume_name; external = true; };
      caddy_config = { name = c.config_volume_name; external = true; };
    };
  };
in
{
  inherit compose caddyfile;
  package = pkgs.runCommand "caddy-compose" { } ''
    mkdir -p "$out/conf"
    cp ${yaml.generate "docker-compose.yml" compose} "$out/docker-compose.yml"
    cp ${pkgs.writeText "Caddyfile" caddyfile} "$out/conf/Caddyfile"
    cp ${pkgs.writeText "Dockerfile" (builtins.readFile ./Dockerfile)} "$out/Dockerfile"
    cp ${pkgs.writeText "dockerignore" (builtins.readFile ./.dockerignore)} "$out/.dockerignore"
  '';
}
