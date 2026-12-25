# Invitation-only signup. One flow per group: the flow chosen for an invitation decides what
# the new account can open.
{ pkgs, settings }:
let
  inherit (pkgs) lib;
  q = builtins.toJSON;
  groups = lib.getAttrs [ "friends" "family" ] settings.identity.groups;

  prompt = order: field: type: label: {
    model = "authentik_stages_prompt.prompt";
    id = "prompt-${field}";
    identifiers.name = "homelab-invite-${field}";
    attrs = { field_key = field; inherit type label order; required = true; };
  };
  fields = [ "username" "name" "email" "password" "password_repeat" ];

  shared = [
    {
      model = "authentik_policies_password.passwordpolicy";
      id = "password-policy";
      identifiers.name = "homelab-invite-password";
      attrs = {
        password_field = "password";
        check_static_rules = true;
        length_min = 12;
        error_message = "12 caractères minimum / At least 12 characters";
      };
    }
    (prompt 0 "username" "username" "Identifiant / Username")
    (prompt 1 "name" "text" "Nom / Name")
    (prompt 2 "email" "email" "E-mail")
    (prompt 3 "password" "password" "Mot de passe / Password")
    (prompt 4 "password_repeat" "password" "Encore une fois / Repeat password")
    {
      model = "authentik_stages_invitation.invitationstage";
      id = "invitation-stage";
      identifiers.name = "homelab-invite";
      attrs.continue_flow_without_invitation = false;
    }
    {
      model = "authentik_stages_prompt.promptstage";
      id = "prompt-stage";
      identifiers.name = "homelab-invite-details";
      attrs = {
        fields = map (field: "@KeyOf prompt-${field}") fields;
        validation_policies = [ "@KeyOf password-policy" ];
      };
    }
    {
      model = "authentik_stages_user_login.userloginstage";
      id = "login-stage";
      identifiers.name = "homelab-invite-login";
      attrs = { };
    }
  ];

  flow = key: group: [
    {
      model = "authentik_flows.flow";
      id = "flow-${key}";
      identifiers.slug = "homelab-invite-${key}";
      attrs = {
        name = "homelab-invite-${key}";
        title = "Bienvenue / Welcome";
        designation = "enrollment";
        authentication = "require_unauthenticated";
      };
    }
    {
      model = "authentik_stages_user_write.userwritestage";
      id = "write-${key}";
      identifiers.name = "homelab-invite-write-${key}";
      attrs = {
        user_creation_mode = "always_create";
        user_type = "internal";
        create_users_group = "@Find ${group}";
      };
    }
  ] ++ lib.imap1 (index: stage: {
    model = "authentik_flows.flowstagebinding";
    identifiers = { target = "@KeyOf flow-${key}"; stage = "@KeyOf ${stage}"; order = 10 * index; };
  }) [ "invitation-stage" "prompt-stage" "write-${key}" "login-stage" ];

  entries = shared ++ lib.concatLists (lib.mapAttrsToList flow groups);
  # JSON is YAML; only Authentik's own tags have to be written unquoted.
  tagged = builtins.replaceStrings
    (map (s: q "@KeyOf ${s}") keys ++ map (g: q "@Find ${g}") (builtins.attrValues groups))
    (map (s: "!KeyOf ${s}") keys ++ map (g: "!Find [authentik_core.group, [name, ${q g}]]") (builtins.attrValues groups));
  keys = [ "password-policy" "invitation-stage" "prompt-stage" "login-stage" ]
    ++ map (field: "prompt-${field}") fields
    ++ lib.concatMap (key: [ "flow-${key}" "write-${key}" ]) (builtins.attrNames groups);
in
pkgs.writeText "invitations.yaml" (tagged (q {
  version = 1;
  metadata.name = "Infrastructure invitations";
  inherit entries;
}))
