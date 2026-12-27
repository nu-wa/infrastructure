# The mail server's directory, a third one on the same LDAP outpost. Only members of the mail group
# have a mailbox, and it takes app passwords only: a person's own password never goes into a mail
# program. No one-time code, which mail programs cannot send. Its reader is the mail server's own
# account. Applied after oidc.nix and linux-ldap.yaml, and before media-directory.nix.
{ pkgs, settings }:
let
  inherit (pkgs) lib;
  s = settings;
  d = s.apps.mail_directory;
  q = builtins.toJSON;
  mediaDirectory = (s.apps.media_directory or null) != null;
in pkgs.writeText "mail-directory.yaml" ''
  version: 1
  metadata:
    name: Mail directory
  entries:
    # Members are added by hand in Authentik: no list here, or applying this again would reset it.
    - model: authentik_core.group
      id: mail-users
      identifiers: {name: ${q d.group}}
    - model: authentik_rbac.role
      id: mail-reader-role
      identifiers: {name: Mail directory reader}
    - model: authentik_core.user
      id: mail-reader
      identifiers: {username: ${q d.bind_username}}
      attrs:
        name: Mail directory reader
        type: service_account
        is_active: true
        password: !Env MAIL_LDAP_PASSWORD
        roles:
          - !KeyOf mail-reader-role
    # The bind flow accepts app passwords and nothing else, so the reader needs one too.
    - model: authentik_core.token
      identifiers: {identifier: mail-reader-app-password}
      attrs:
        user: !KeyOf mail-reader
        intent: app_password
        expiring: false
        key: !Env MAIL_LDAP_PASSWORD
    - model: authentik_flows.flow
      id: mail-bind-flow
      identifiers: {slug: infrastructure-mail-ldap-bind}
      attrs:
        name: Mail LDAP bind
        title: Mail LDAP bind
        designation: authentication
    - model: authentik_stages_identification.identificationstage
      id: mail-identification
      identifiers: {name: infrastructure-mail-ldap-identification}
      attrs:
        user_fields: [username]
    - model: authentik_stages_password.passwordstage
      id: mail-password
      identifiers: {name: infrastructure-mail-ldap-password}
      attrs:
        backends: [authentik.core.auth.TokenBackend]
    - model: authentik_stages_user_login.userloginstage
      id: mail-login
      identifiers: {name: infrastructure-mail-ldap-login}
    - model: authentik_flows.flowstagebinding
      identifiers: {target: !KeyOf mail-bind-flow, stage: !KeyOf mail-identification, order: 10}
    - model: authentik_flows.flowstagebinding
      identifiers: {target: !KeyOf mail-bind-flow, stage: !KeyOf mail-password, order: 30}
    - model: authentik_flows.flowstagebinding
      identifiers: {target: !KeyOf mail-bind-flow, stage: !KeyOf mail-login, order: 40}
    - model: authentik_providers_ldap.ldapprovider
      id: mail-provider
      identifiers: {name: Infrastructure mail directory}
      attrs:
        authentication_flow: !KeyOf mail-bind-flow
        authorization_flow: !KeyOf mail-bind-flow
        invalidation_flow: !Find [authentik_flows.flow, [slug, default-provider-invalidation-flow]]
        base_dn: ${q d.base_dn}
        bind_mode: direct
        search_mode: direct
        mfa_support: false
      permissions:
        - permission: authentik_providers_ldap.search_full_directory
          role: !KeyOf mail-reader-role
    - model: authentik_core.application
      id: mail-application
      identifiers: {slug: infrastructure-mail-directory}
      attrs:
        name: Mail directory
        provider: !KeyOf mail-provider
        policy_engine_mode: any
    - model: authentik_policies.policybinding
      identifiers: {target: !KeyOf mail-application, user: !KeyOf mail-reader, order: 0}
      attrs: {enabled: true}
    - model: authentik_policies.policybinding
      identifiers: {target: !KeyOf mail-application, group: !KeyOf mail-users, order: 1}
      attrs: {enabled: true}
    ${lib.optionalString (!mediaDirectory) (lib.concatStringsSep "\n  " [
    "- model: authentik_outposts.outpost"
    "  identifiers: {name: ${q s.access.ldap.outpost_name}}"
    "  attrs:"
    "    type: ldap"
    "    config: {}"
    "    providers:"
    "      - !Find [authentik_providers_ldap.ldapprovider, [name, ${q s.access.ldap.provider_name}]]"
    "      - !KeyOf mail-provider"
  ])}
''
