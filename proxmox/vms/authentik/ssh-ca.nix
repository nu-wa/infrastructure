{ lib, pkgs, ... }:
let
  s = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  c = s.identity.ssh;
  address = builtins.head (lib.splitString "/" s.authentik.address);
  template = pkgs.writeText "ssh-user.tpl" ''
    {{- $name := index .Token ${builtins.toJSON c.username_claim} -}}
    {{- if not (kindIs "string" $name) -}}{{ fail "Missing Linux username" }}{{- end -}}
    {{- if not (regexMatch "^[a-z_][a-z0-9_-]{0,31}$" $name) -}}{{ fail "Invalid Linux username" }}{{- end -}}
    {{- if has $name (list "root" "nobody" "postgres" "authentik" "step-ca" ${builtins.toJSON s.access.bootstrap_username}) -}}{{ fail "Local accounts cannot use OIDC" }}{{- end -}}
    {
      "type": "user",
      "keyId": {{ toJson .Token.sub }},
      "principals": [{{ toJson $name }}],
      "extensions": {"permit-pty": "", "permit-port-forwarding": ""}
    }
  '';
in {
  services.step-ca = {
    enable = true;
    openFirewall = false;
    inherit address;
    port = c.port;
    intermediatePasswordFile = c.password_file;
    settings = {
      root = "${c.state_directory}/certs/root_ca.crt";
      crt = "${c.state_directory}/certs/intermediate_ca.crt";
      key = "${c.state_directory}/secrets/intermediate_ca_key";
      dnsNames = [ c.hostname ];
      ssh.userKey = "${c.state_directory}/secrets/ssh_user_ca_key";
      db = { type = "badgerv2"; dataSource = "${c.state_directory}/db"; };
      authority.provisioners = [ {
        type = "OIDC";
        name = "authentik";
        clientID = c.client_id;
        clientSecret = "";
        configurationEndpoint = "https://${s.authentik.public_hostname}/application/o/${c.slug}/.well-known/openid-configuration";
        listenAddress = "127.0.0.1:10000";
        scopes = [ "openid" "profile" "email" "groups" "linux" ];
        admins = [ ];
        groups = [ s.access.ldap.login_group ];
        claims = {
          enableSSHCA = true;
          minUserSSHCertDuration = "5m";
          defaultUserSSHCertDuration = c.lifetime;
          maxUserSSHCertDuration = c.lifetime;
          disableRenewal = true;
        };
        options.ssh.templateFile = toString template;
        options.x509.template = ''{{ fail "This provisioner only issues SSH certificates" }}'';
      } ];
    };
  };
  systemd.services.step-ca.unitConfig.ConditionPathExists = [ c.password_file "${c.state_directory}/secrets/ssh_user_ca_key" ];
  networking.firewall.extraInputRules = ''
    ip saddr { ${lib.concatStringsSep ", " s.caddy.private_sources} } tcp dport ${toString c.port} accept
  '';
  environment.systemPackages = [ pkgs.step-cli ];
}
