{ pkgs, settings }:
let
  inherit (pkgs) lib;
  s = settings;
  i = s.identity;
  q = builtins.toJSON;
  adminNames = s.apps.admin_names or [ ];
  adminHosts = map (name: "${name}.${s.apps.domain}") adminNames ++ s.apps.admin_hosts or [ ];
  groups = lib.unique (builtins.attrValues i.groups ++ [ s.access.ldap.login_group s.access.ldap.sudo_group ]);
  clients = {
    netbird = { inherit (s.netbird) client_id slug; type = "confidential"; secret = "NETBIRD_OIDC_CLIENT_SECRET"; redirects = [ "https://${s.netbird.hostname}/oauth2/callback" ]; groups = builtins.attrValues i.groups; };
    kubernetes = { inherit (i.kubernetes) client_id slug; type = "public"; redirects = [ i.kubernetes.redirect_uri ]; groups = [ i.groups.administrators i.groups.technical ]; };
    proxmox = { inherit (i.proxmox) client_id slug; type = "public"; redirects = [ (lib.removeSuffix "/" s.proxmox.gui_url) ]; groups = [ i.groups.administrators i.groups.technical ]; };
    ssh = { inherit (i.ssh) client_id slug; type = "public"; redirects = [ "http://127.0.0.1:10000" ]; groups = [ s.access.ldap.login_group ]; };
  } // lib.optionalAttrs ((s.forgejo.login_groups or [ ]) != [ ]) {
    # "Authentik" in the redirect is the name of the login in vms/forgejo/configuration.nix.
    forgejo = {
      client_id = "forgejo";
      slug = "forgejo";
      type = "confidential";
      secret = "FORGEJO_OIDC_CLIENT_SECRET";
      redirects = [ "https://forge.${s.public_domain}/user/oauth2/Authentik/callback" ];
      groups = map (key: i.groups.${key}) s.forgejo.login_groups;
    };
  } // lib.optionalAttrs ((s.nightshift or null) != null) {
    # Nightshift signs people in itself, so this is its own login and not the one ksbh asks for.
    nightshift = {
      client_id = "nightshift";
      slug = "nightshift";
      type = "confidential";
      secret = "NIGHTSHIFT_OIDC_CLIENT_SECRET";
      grants = [ "authorization_code" "refresh_token" ];
      redirects = [ "https://${s.nightshift.hostname}/api/v1/auth/oidc/callback" ];
      groups = map (key: i.groups.${key}) s.apps.admin_groups;
    };
  } // lib.optionalAttrs ((s.mailarr or null) != null) {
    # Mailarr signs people in itself.
    mailarr = {
      client_id = "mailarr";
      slug = "mailarr";
      type = "confidential";
      secret = "MAILARR_OIDC_CLIENT_SECRET";
      grants = [ "authorization_code" "refresh_token" ];
      redirects = [ "https://${s.mailarr.hostname}/auth/callback" ];
      groups = map (key: i.groups.${key}) s.apps.admin_groups;
    };
  } // lib.optionalAttrs ((s.penpot or null) != null) {
    # Penpot signs people in itself.
    penpot = {
      client_id = "penpot";
      slug = "penpot";
      type = "confidential";
      secret = "PENPOT_OIDC_CLIENT_SECRET";
      grants = [ "authorization_code" "refresh_token" ];
      redirects = [ "https://${s.penpot.hostname}/api/auth/oidc/callback" ];
      groups = map (key: i.groups.${key}) s.apps.admin_groups;
    };
  } // lib.optionalAttrs ((s.apps or null) != null) {
    # ksbh asks for this login in front of every app. It lets in whoever
    # Authentik lets in, so the groups here are what decides. "sso" is the module's name there.
    apps = {
      inherit (s.apps) client_id slug;
      type = "confidential";
      secret = "KSBH_OIDC_CLIENT_SECRET";
      redirects = map (name: "https://${name}.${s.apps.domain}/_ksbh/modules/sso/callback") (lib.subtractLists adminNames s.apps.names);
      groups = map (key: i.groups.${key}) s.apps.groups;
    };
  } // lib.optionalAttrs (adminHosts != [ ]) {
    # The same login for fewer groups, for apps without accounts of their own: whoever gets in
    # controls everything there. "sso-admins" is the module's name in ksbh.
    apps-admin = {
      client_id = "${s.apps.client_id}-admins";
      slug = "${s.apps.slug}-admins";
      type = "confidential";
      secret = "KSBH_OIDC_CLIENT_SECRET";
      redirects = map (host: "https://${host}/_ksbh/modules/sso-admins/callback") adminHosts;
      groups = map (key: i.groups.${key}) s.apps.admin_groups;
    };
  } // lib.optionalAttrs ((s.apps.grafana or null) != null) {
    # Grafana's own accounts. Which group gets which role is decided in its Helm values.
    grafana = {
      client_id = "grafana";
      slug = "grafana";
      type = "confidential";
      secret = "GRAFANA_OIDC_CLIENT_SECRET";
      redirects = [ "https://${s.apps.grafana}.${s.apps.domain}/login/generic_oauth" ];
      groups = map (key: i.groups.${key}) s.apps.groups;
    };
  };
  # Each entry is written flush-left and indented as a whole: Nix strips indentation from
  # '' strings, so splicing multi-line strings into a template produces invalid YAML.
  indent = block: lib.concatMapStrings (line: "  " + line + "\n")
    (lib.filter (line: line != "") (lib.splitString "\n" block));

  group = name: ''
    - model: authentik_core.group
      id: ${name}
      identifiers: {name: ${q name}}
      attrs: {is_superuser: false}
  '';

  scopes = [
    ''
      - model: authentik_providers_oauth2.scopemapping
        id: infrastructure-groups
        identifiers: {name: Infrastructure groups}
        attrs:
          scope_name: groups
          expression: |
            return {"groups": list(request.user.ak_groups.values_list("name", flat=True))}
    ''
    ''
      - model: authentik_providers_oauth2.scopemapping
        id: infrastructure-linux-username
        identifiers: {name: Infrastructure Linux username}
        attrs:
          scope_name: linux
          expression: |
            return {${q i.ssh.username_claim}: request.user.username}
    ''
  ];

  provider = name: c: ''
    - model: authentik_providers_oauth2.oauth2provider
      id: ${name}-provider
      identifiers: {name: ${q "Infrastructure ${name}"}}
      attrs:
        client_id: ${q c.client_id}
        client_type: ${c.type}
        client_secret: ${if c.type == "confidential" then "!Env ${c.secret}" else ''""''}
        authorization_flow: !Find [authentik_flows.flow, [slug, default-provider-authorization-implicit-consent]]
        invalidation_flow: !Find [authentik_flows.flow, [slug, default-provider-invalidation-flow]]
        signing_key: !Find [authentik_crypto.certificatekeypair, [name, ${q i.signing_certificate_name}]]
        sub_mode: hashed_user_id
        ${lib.optionalString (c ? grants) "grant_types: ${q c.grants}"}
        access_token_validity: minutes=5
        include_claims_in_id_token: true
        redirect_uris:
          ${lib.concatMapStringsSep "\n      " (url: "- {matching_mode: strict, url: ${q url}}") c.redirects}
        property_mappings:
          - !Find [authentik_providers_oauth2.scopemapping, [managed, goauthentik.io/providers/oauth2/scope-openid]]
          - !Find [authentik_providers_oauth2.scopemapping, [managed, goauthentik.io/providers/oauth2/scope-email]]
          - !Find [authentik_providers_oauth2.scopemapping, [managed, goauthentik.io/providers/oauth2/scope-profile]]
          - !KeyOf infrastructure-groups
          ${lib.optionalString (name == "ssh") "- !KeyOf infrastructure-linux-username"}
  '';

  application = name: c: ''
    - model: authentik_core.application
      id: ${name}-application
      identifiers: {slug: ${q c.slug}}
      attrs:
        name: ${q "Infrastructure ${name}"}
        provider: !KeyOf ${name}-provider
        policy_engine_mode: any
  '';

  binding = name: index: member: ''
    - model: authentik_policies.policybinding
      identifiers:
        target: !KeyOf ${name}-application
        group: !KeyOf ${member}
        order: ${toString index}
      attrs: {enabled: true}
  '';

  entries = map group groups ++ scopes ++ lib.concatLists (lib.mapAttrsToList (name: c:
    [ (provider name c) (application name c) ] ++ lib.imap0 (binding name) c.groups) clients);
in pkgs.writeText "oidc.yaml" (''
  version: 1
  metadata:
    name: Infrastructure OIDC
  entries:
'' + lib.concatMapStrings indent entries)
