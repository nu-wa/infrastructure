# One PostgreSQL server for every application. Each application has its own login, and may
# only connect from the address it actually runs on. Traffic is not encrypted: it never
# leaves the host's virtual bridges.
{ config, lib, pkgs, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  host = infra.vms.database;
  ip = address: builtins.head (lib.splitString "/" address);
  network = infra.networks.${host.network};
  postgresql = pkgs.postgresql_18;

  # `name` is the dump's file name; Harbor calls its database "registry".
  databases = [
    { name = "authentik"; database = "authentik"; owner = "authentik"; from = "${ip infra.vms.authentik.address}/32"; }
    { name = "forgejo"; database = "forgejo"; owner = "forgejo"; from = "${ip infra.vms.forgejo.address}/32"; }
    { name = "harbor"; database = "registry"; owner = "harbor"; from = "${ip infra.vms.harbor.address}/32"; }
    # Mail and ksbh run on Kubernetes, so their pods arrive with a node's address.
    { name = "mailu"; database = "mailu"; owner = "mailu"; from = infra.networks.k8s.cidr; }
    { name = "roundcube"; database = "roundcube"; owner = "mailu"; from = infra.networks.k8s.cidr; }
    # ksbh gives each module with a database (ban-list) a login role of its own, named ksbh_*.
    { name = "ksbh"; database = "ksbh"; owner = "ksbh"; from = infra.networks.k8s.cidr; moduleRoles = true; }
  ] ++ lib.optional (infra.database.stalwart or false)
    { name = "stalwart"; database = "stalwart"; owner = "stalwart"; from = infra.networks.k8s.cidr; }
  ++ lib.optional ((infra.nightshift or null) != null)
    { name = "nightshift"; database = "nightshift"; owner = "nightshift"; from = infra.networks.k8s.cidr; }
  ++ lib.optional ((infra.penpot or null) != null)
    { name = "penpot"; database = "penpot"; owner = "penpot"; from = infra.networks.k8s.cidr; }
  ++ lib.optionals ((infra.mailarr or null) != null) [
    { name = "mailarr"; database = "mailarr"; owner = "mailarr"; from = infra.networks.k8s.cidr; }
    { name = "mailarr-jobs"; database = "mailarr_jobs"; owner = "mailarr"; from = infra.networks.k8s.cidr; }
  ];
  owners = lib.unique (map (d: d.owner) databases);
  withModuleRoles = builtins.filter (d: d.moduleRoles or false) databases;
  passwordFile = owner: "/run/secrets/db-${owner}";
  dumpDirectory = "/var/backup/postgresql";
  offsite = infra.database.offsite_repository or null;

  # sudo db-restore DIR: load <name>.dump files (pg_dump -Fc) into databases that are still empty.
  restore = pkgs.writeShellApplication {
    name = "db-restore";
    runtimeInputs = [ postgresql pkgs.util-linux ];
    text = ''
      [ "$(id -u)" = 0 ] || { echo "run with sudo" >&2; exit 1; }
      dir=''${1:?usage: db-restore DUMP_DIR}
      sql() { runuser -u postgres -- psql --no-psqlrc -v ON_ERROR_STOP=1 -At "$@"; }
      restored=0
      for entry in ${lib.concatMapStringsSep " " (d: "${d.name}:${d.database}:${d.owner}") databases}; do
        IFS=: read -r name database owner <<<"$entry"
        dump="$dir/$name.dump"
        [ -f "$dump" ] || { echo "skip $database: no $dump"; continue; }
        tables=$(sql -d "$database" -c "select count(*) from pg_tables where schemaname not in ('pg_catalog','information_schema')")
        [ "$tables" = 0 ] || { echo "skip $database: it already has $tables tables"; continue; }
        # One transaction: a failed restore leaves the database empty, ready to retry.
        runuser -u postgres -- pg_restore --no-owner --no-privileges --role="$owner" \
          --single-transaction -d "$database" <"$dump"
        echo "restored $database"
        restored=$((restored + 1))
      done
      echo "$restored database(s) restored"
    '';
  };
in
{
  imports = [ ../../nix/image.nix (import ../../nix/access.nix { role = "database"; }) ];

  networking.hostName = host.name;
  networking.domain = infra.internal_domain;
  networking.useDHCP = false;
  networking.useNetworkd = true;
  networking.nameservers = [ (ip network.address) ];
  services.resolved.enable = false;
  time.timeZone = infra.timezone;
  system.stateVersion = "26.05";

  systemd.network.links."10-uplink" = {
    matchConfig.MACAddress = host.mac;
    linkConfig.Name = "uplink";
  };
  systemd.network.networks."20-uplink" = {
    matchConfig.Name = "uplink";
    address = [ host.address ];
    routes = [ { Gateway = ip network.address; } ];
    networkConfig = { DHCP = "no"; IPv6AcceptRA = false; LinkLocalAddressing = "no"; };
  };

  networking.nftables.enable = true;
  networking.firewall.enable = true;
  networking.firewall.extraInputRules = ''
    ip saddr { ${ip infra.workstation.address}, ${ip network.address} } tcp dport 22 accept
    ${lib.concatMapStringsSep "\n" (from: "ip saddr ${from} tcp dport 5432 accept") (lib.unique (map (d: d.from) databases))}
  '';

  services.postgresql = {
    enable = true;
    package = postgresql;
    enableTCPIP = true;
    settings = {
      password_encryption = "scram-sha-256";
      # Authentik keeps its cache, queue and sessions here, and Harbor opens pools of its own.
      max_connections = 300;
      shared_buffers = "512MB";
    };
    authentication = lib.mkForce ''
      local all postgres peer
      ${lib.concatMapStringsSep "\n" (d: "host ${d.database} ${d.owner} ${d.from} scram-sha-256") databases}
      ${lib.concatMapStringsSep "\n" (d: "host ${d.database} /^${d.owner}_ ${d.from} scram-sha-256") withModuleRoles}
    '';
  };

  services.prometheus.exporters.postgres = {
    enable = true;
    port = 9187;
    runAsLocalSuperUser = true;
  };
  # It runs as the same user as PostgreSQL. After a power cut PostgreSQL refuses to start when a
  # process of its own user has its old process number, so nothing of that user may start first.
  systemd.services.prometheus-postgres-exporter.after = [ "postgresql.service" ];

  # Logins, passwords and databases. Runs on every boot, so a changed password applies.
  systemd.services.database-setup = {
    wantedBy = [ "multi-user.target" ];
    after = [ "postgresql.service" "sops-install-secrets.service" ];
    requires = [ "postgresql.service" ];
    unitConfig.ConditionPathExists = map passwordFile owners;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      User = "postgres";
      LoadCredential = map (owner: "${owner}:${passwordFile owner}") owners;
    };
    path = [ postgresql pkgs.coreutils ];
    script = ''
      set -euo pipefail
      sql() { psql --no-psqlrc -v ON_ERROR_STOP=1 -At --dbname=postgres "$@"; }
      for owner in ${toString owners}; do
        test -s "$CREDENTIALS_DIRECTORY/$owner"
        PASSWORD="$(cat "$CREDENTIALS_DIRECTORY/$owner")" OWNER="$owner" sql <<'SQL'
      \getenv password PASSWORD
      \getenv owner OWNER
      SELECT format('CREATE ROLE %I LOGIN', :'owner') WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'owner') \gexec
      SELECT format('ALTER ROLE %I PASSWORD %L', :'owner', :'password') \gexec
      SQL
      done
      for entry in ${lib.concatMapStringsSep " " (d: "${d.database}:${d.owner}") databases}; do
        database=''${entry%:*} owner=''${entry#*:}
        [ -n "$(sql -c "select 1 from pg_database where datname = '$database'")" ] ||
          sql -c "create database \"$database\" owner \"$owner\""
        sql -c "revoke connect on database \"$database\" from public"
      done
      # The owner creates the module roles, and they have to be able to connect. Who may log in to
      # this database at all is still limited by the authentication rules above.
      ${lib.concatMapStringsSep "\n" (d: ''
        sql -c 'alter role "${d.owner}" createrole'
        sql -c 'grant connect on database "${d.database}" to public'
      '') withModuleRoles}
    '';
  };

  # Nightly dumps, in the format db-restore reads. The one before is kept as .previous.
  systemd.services.database-dump = {
    after = [ "database-setup.service" ];
    requires = [ "postgresql.service" ];
    serviceConfig = { Type = "oneshot"; User = "postgres"; UMask = "0077"; };
    path = [ postgresql pkgs.coreutils ];
    script = ''
      set -euo pipefail
      for entry in ${lib.concatMapStringsSep " " (d: "${d.name}:${d.database}") databases}; do
        file=${dumpDirectory}/''${entry%:*}.dump
        pg_dump -Fc --file="$file.new" "''${entry#*:}"
        [ ! -f "$file" ] || mv "$file" "$file.previous"
        mv "$file.new" "$file"
      done
    '';
  };
  systemd.timers.database-dump = {
    wantedBy = [ "timers.target" ];
    timerConfig = { OnCalendar = "*-*-* 02:15:00"; Persistent = true; };
  };
  systemd.tmpfiles.rules = [ "d ${dumpDirectory} 0700 postgres postgres -" ];

  # Copy off the server, when `database.offsite_repository` names a place for it.
  services.restic.backups = lib.mkIf (offsite != null) {
    database = {
      repository = offsite;
      passwordFile = "/run/secrets/restic_password";
      initialize = true;
      paths = [ dumpDirectory ];
      backupPrepareCommand = "${config.systemd.package}/bin/systemctl start database-dump.service";
      pruneOpts = [ "--keep-daily 7" "--keep-weekly 4" "--keep-monthly 6" ];
      timerConfig = { OnCalendar = "*-*-* 02:45:00"; Persistent = true; };
    };
  };
  programs.ssh.extraConfig = lib.mkIf (offsite != null) ''
    Host *.your-storagebox.de
      Port 23
      IdentityFile /run/secrets/storagebox_key
      StrictHostKeyChecking accept-new
  '';

  environment.systemPackages = [ restore pkgs.curl ];
  nix.settings.experimental-features = [ "nix-command" "flakes" ];

  assertions = [
    { assertion = (infra.secrets.database.encrypted_file or null) != null; message = "The database VM needs its encrypted passwords."; }
  ];
}
