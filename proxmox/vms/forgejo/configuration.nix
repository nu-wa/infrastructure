{ lib, pkgs, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  login = pkgs.writeText "authentik-login.sh" ''
    set -eu
    id=$(forgejo admin auth list | awk '$2 == "Authentik" { print $1 }')
    if [ -n "$id" ]; then set -- update-oauth --id "$id"; else set -- add-oauth; fi
    forgejo admin auth "$@" --name Authentik --provider openidConnect \
      --key forgejo --secret "$AUTHENTIK_CLIENT_SECRET" \
      --auto-discover-url https://${infra.authentik.public_hostname}/application/o/forgejo/.well-known/openid-configuration \
      --scopes email --scopes profile --scopes groups \
      --group-claim-name groups --admin-group ${infra.identity.groups.administrators}
  '';
in
{
  imports = [ (import ../../nix/service-vm.nix { role = "forgejo"; }) ];

  # Forgejo keeps its logins in the database, so they are set with its own command. Authentik
  # administrators are administrators here too.
  systemd.services.forgejo-authentik = lib.mkIf (infra.forgejo.login_groups != [ ]) {
    description = "Offer the Authentik login in Forgejo";
    wantedBy = [ "multi-user.target" ];
    after = [ "compose-forgejo.service" ];
    partOf = [ "compose-forgejo.service" ];
    unitConfig = {
      ConditionPathExists = "/var/lib/infrastructure/forgejo-start-approved";
      StartLimitIntervalSec = 0;
    };
    path = [ pkgs.docker ];
    # Fails while Forgejo or Authentik is still starting, and is then tried again.
    script = "docker exec -i forgejo sh < ${login}";
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      Restart = "on-failure";
      RestartSec = 15;
    };
  };
}
