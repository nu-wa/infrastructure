# A guest's secrets: one SOPS file per guest, opened only by that guest's own age key.
# sops-nix decrypts into memory on every boot and switch, so reboots need no one. The
# paths below are where services already look; each becomes a link into /run/secrets.
{ role, settings }:
{ config, lib, pkgs, ... }:
let
  file = settings.secrets.${role}.encrypted_file or null;
  keyFile = "/var/lib/sops-nix/key.txt";
  enrolled = builtins.elem role settings.access.ldap.enabled_vms;
  # Roles that import netbird-peer.nix, and the router, which has its own NetBird client.
  peer = builtins.elem role [ "router" "workstation" "caddy" "forgejo" "garage" "harbor" "runner" "nfs" "crowdsec" ];
  localTls = (settings.lab or { }).local_tls_enabled or false;
  at = path: { inherit path; mode = "0400"; };
  nightshift = (settings.nightshift or null) != null;
  mailarr = (settings.mailarr or null) != null;
  penpot = (settings.penpot or null) != null;
  authentikOwned = key: {
    inherit key;
    uid = settings.authentik.service_uid;
    gid = settings.authentik.service_gid;
    mode = "0400";
  };

  byRole = {
    database = {
      db-authentik = { key = "authentik_password"; };
      db-forgejo = { key = "forgejo_password"; };
      db-harbor = { key = "harbor_password"; };
      db-mailu = { key = "mailu_password"; };
      db-ksbh = { key = "ksbh_password"; };
    } // lib.optionalAttrs (settings.database.stalwart or false) {
      # A file of its own, so adding it did not mean opening the others.
      db-stalwart = { key = "stalwart_password"; sopsFile = ../secrets/vms/database-stalwart.sops.yaml; };
    } // lib.optionalAttrs nightshift {
      db-nightshift = { key = "nightshift_password"; sopsFile = ../secrets/vms/database-nightshift.sops.yaml; };
    } // lib.optionalAttrs mailarr {
      db-mailarr = { key = "mailarr_password"; sopsFile = ../secrets/vms/database-mailarr.sops.yaml; };
    } // lib.optionalAttrs penpot {
      db-penpot = { key = "penpot_password"; sopsFile = ../secrets/vms/database-penpot.sops.yaml; };
    } // lib.optionalAttrs ((settings.database.offsite_repository or null) != null) {
      restic_password = { };
      storagebox_key = { };
    };
    authentik = {
      authentik-db-password = authentikOwned "postgresql_password";
      authentik-secret-key = authentikOwned "authentik_secret_key";
      oidc_env = at settings.identity.blueprint_environment_file;
      ldap_outpost_env = at settings.authentik.ldap_outpost_environment_file;
      step_ca_password = at settings.identity.ssh.password_file;
      # Password of the built-in `akadmin`, read only when the database is first set up.
      bootstrap_env = { mode = "0400"; };
    } // lib.optionalAttrs ((settings.authentik.email or null) != null) {
      authentik-smtp-password = authentikOwned "authentik_smtp_password";
    } // lib.optionalAttrs nightshift {
      nightshift_oidc_env = { sopsFile = ../secrets/vms/authentik-nightshift.sops.yaml; mode = "0400"; };
    } // lib.optionalAttrs mailarr {
      mailarr_oidc_env = { sopsFile = ../secrets/vms/authentik-mailarr.sops.yaml; mode = "0400"; };
    } // lib.optionalAttrs penpot {
      penpot_oidc_env = { sopsFile = ../secrets/vms/authentik-penpot.sops.yaml; mode = "0400"; };
    };
    netbird.netbird_env = at settings.netbird.environment_file;
    caddy = lib.optionalAttrs (!localTls) { ovh_env = at "${settings.caddy.compose_directory}/.env.ovh"; };
    forgejo.forgejo_env = at settings.forgejo.environment_file;
    garage.garage_toml = at settings.garage.config_file;
    harbor = { postgresql_password = { }; redis_password = { }; admin_password = { }; };
    runner = {
      runner_env = at settings.runner.environment_file;
      runner_file = { mode = "0400"; };
      docker_config = { mode = "0400"; };
    };
  };

  # Harbor wants its passwords inside its own configuration files.
  harbor = settings.harbor;
  secret = name: config.sops.placeholder.${name};
  harborTemplates = {
    "harbor.yml" = {
      path = "${harbor.compose_directory}/harbor.yml";
      content = builtins.replaceStrings
        [ "\${POSTGRESQL_PASSWORD}" "\${REDIS_PASSWORD}" "\${HARBOR_ADMIN_PASSWORD}" ]
        [ (secret "postgresql_password") (secret "redis_password") (secret "admin_password") ]
        (builtins.toJSON (import ../vms/harbor/compose.nix {
          inherit pkgs;
          settings = harbor;
          databaseAddress = settings.vms.database.address;
        }).harborConfig);
    };
    "env.redis" = {
      path = "${harbor.compose_directory}/.env.redis";
      content = "REDIS_PASSWORD=${secret "redis_password"}\n";
    };
  };
in
{
  config = lib.mkIf (file != null) {
    # A new VM has no key yet. As a unit that is skipped until the key exists, decryption
    # does not make activation fail, which first-boot setup depends on.
    systemd.services.sops-install-secrets.unitConfig.ConditionPathExists = keyFile;

    sops = {
      useSystemdActivation = true;
      defaultSopsFile = ../. + "/${file}";
      age.keyFile = keyFile;
      age.sshKeyPaths = [ ];
      gnupg.sshKeyPaths = [ ];
      secrets = (byRole.${role} or { })
        // lib.optionalAttrs enrolled { sssd_env = at settings.access.ldap.environment_files.${role}; }
        // lib.optionalAttrs peer { netbird_setup_key = at settings.netbird.router_setup_key_file; };
      templates = lib.optionalAttrs (role == "harbor") harborTemplates;
    };
  };
}
