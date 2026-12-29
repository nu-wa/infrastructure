{ role, settings ? builtins.fromJSON (builtins.readFile ../generated/configuration.json) }:
{ config, lib, pkgs, ... }:
let
  infra = settings;
  a = infra.access;
  ldap = a.ldap;
  enrolled = builtins.elem role ldap.enabled_vms;
  loginGroups = ldap.login_groups.${role} or [ ];
  sudoGroups = ldap.sudo_groups.${role} or [ ];
  groupMembershipFilter = groups:
    if groups == [ ] then "(!(objectClass=*))" else
    "(|${lib.concatMapStringsSep "" (group: "(memberOf=cn=${group},ou=groups,${ldap.base_dn})") groups})";
  loginFilter = "(&(ak-active=true)(memberOf=cn=${ldap.login_group},ou=groups,${ldap.base_dn})${groupMembershipFilter loginGroups})";
  recoveryKeys = a.recovery_authorized_keys.${role} or [ ];
  lab = infra.lab or { };
  trustLabCA = (lab.local_tls_enabled or false) &&
    (lab.tls_ca_certificate or null) != null &&
    builtins.elem role (lab.tls_ca_trusted_nixos_roles or [ ]);
  pamAccount = service: {
    sssdStrictAccess = true;
    rules.account = {
      localuser = {
        order = config.security.pam.services.${service}.rules.account.sss.order - 10;
        control = "[success=1 default=ignore]";
        modulePath = "${pkgs.pam}/lib/security/pam_localuser.so";
      };
      sss.control = lib.mkForce "[success=done user_unknown=ignore default=bad]";
    };
  };
in
{
  imports = [
    (import ./secrets.nix { inherit role; settings = infra; })
    (import ./time.nix { inherit role; settings = infra; })
  ];

  services.openssh = {
    enable = true;
    openFirewall = false;
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "no";
      UsePAM = true;
      AllowAgentForwarding = false;
      AllowTcpForwarding = "local";
      AuthenticationMethods = "publickey";
    };
  };

  services.openssh.settings.TrustedUserCAKeys = lib.mkIf (enrolled && a.ssh_ca_public_keys != [ ])
    (toString (pkgs.writeText "ssh-user-ca.pub" (lib.concatStringsSep "\n" a.ssh_ca_public_keys + "\n")));
  services.openssh.extraConfig = lib.mkIf enrolled ''
    Match User ${lib.concatStringsSep "," (builtins.attrNames config.users.users)}
      TrustedUserCAKeys none
    Match all
  '';

  users.mutableUsers = false;
  security.pki.certificates = lib.optionals trustLabCA [ lab.tls_ca_certificate ];
  users.users.${a.bootstrap_username} = {
    isNormalUser = true;
    extraGroups = [ "wheel" ];
    hashedPasswordFile = a.bootstrap_password_hash_files.${role};
    openssh.authorizedKeys.keys = a.admin_authorized_keys ++ recoveryKeys;
  };
  security.sudo = {
    enable = true;
    wheelNeedsPassword = true;
    extraConfig = "Defaults timestamp_timeout=${toString a.sudo_timeout_minutes}";
    extraRules = lib.optionals enrolled [ {
      groups = sudoGroups;
      commands = [ { command = "ALL"; options = [ "PASSWD" ]; } ];
    } ];
  };

  services.sssd = lib.mkIf enrolled {
    enable = true;
    environmentFile = ldap.environment_files.${role};
    settings = {
      sssd = { config_file_version = 2; services = "nss, pam"; domains = "authentik"; };
      nss = { filter_users = "root,${a.bootstrap_username}"; filter_groups = "root"; };
      pam.offline_credentials_expiration = ldap.offline_expiration_days;
      "domain/authentik" = {
        id_provider = "ldap";
        auth_provider = "ldap";
        access_provider = "ldap";
        ldap_uri = "ldaps://${infra.authentik.public_hostname}:${toString ldap.port}";
        ldap_schema = "rfc2307bis";
        ldap_search_base = ldap.base_dn;
        ldap_user_search_base = "ou=users,${ldap.base_dn}";
        ldap_group_search_base = ldap.base_dn;
        ldap_user_object_class = "user";
        ldap_user_name = "cn";
        ldap_group_object_class = "group";
        ldap_group_name = "cn";
        ldap_user_search_filter = loginFilter;
        ldap_access_order = "filter";
        ldap_access_filter = loginFilter;
        ldap_default_bind_dn = ldap.bind_dn;
        ldap_default_authtok = "$SSSD_LDAP_DEFAULT_AUTHTOK";
        ldap_tls_reqcert = "demand";
        # Authentik runs a login flow for every LDAP operation and can take several seconds.
        # With the 6 second default, one slow search marked the whole directory offline, and
        # sudo then refused a correct one-time code without asking Authentik.
        ldap_search_timeout = 30;
        ldap_opt_timeout = 30;
        ldap_network_timeout = 15;
        cache_credentials = ldap.offline_expiration_days > 0;
        enumerate = false;
        use_fully_qualified_names = false;
        fallback_homedir = "/home/%u";
        default_shell = "${pkgs.bashInteractive}/bin/bash";
      } // lib.optionalAttrs (ldap.ca_certificate_file != null) {
        ldap_tls_cacert = ldap.ca_certificate_file;
      };
    };
  };

  environment.etc."ssh/authorized_keys.d/${a.username}" = lib.mkIf enrolled {
    text = lib.concatStringsSep "\n" a.admin_authorized_keys + "\n";
    mode = "0644";
  };
  security.pam.services = lib.mkIf enrolled (lib.genAttrs [ "sshd" "sudo" "login" ] (service: pamAccount service // { makeHomeDir = true; }));

  assertions = [
    { assertion = a.admin_authorized_keys != [ ]; message = "Administrative SSH access is not configured."; }
    { assertion = recoveryKeys != [ ]; message = "Recovery SSH access is not configured."; }
    { assertion = !enrolled || loginGroups != [ ]; message = "Every LDAP-enabled VM needs at least one per-VM login group."; }
    { assertion = !enrolled || builtins.all (group: builtins.elem group loginGroups) sudoGroups; message = "Per-VM sudo groups must also be allowed to log in to that VM."; }
    { assertion = !(builtins.hasAttr a.username config.users.users); message = "The federated login must not conflict with a local account."; }
  ];
}
