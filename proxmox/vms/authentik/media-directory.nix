# A second directory on the same LDAP outpost, for media apps that can only ask for a username and
# password. It is separate from the servers' directory: every app group may use it, there is no
# one-time code, and it lives under its own base DN. Because those apps face the internet, a person
# is refused here after five wrong passwords, for at most a day; their web login keeps working.
# Applied after oidc.nix and linux-ldap.yaml, which define the groups and the outpost.
{ pkgs, settings }:
let
  inherit (pkgs) lib;
  s = settings;
  d = s.apps.media_directory;
  q = builtins.toJSON;
  groups = map (key: s.identity.groups.${key}) s.apps.groups;
in pkgs.writeText "media-directory.yaml" ''
  version: 1
  metadata:
    name: Media directory
  entries:
    - model: authentik_rbac.role
      id: media-reader-role
      identifiers: {name: Media directory reader}
    - model: authentik_core.user
      id: media-reader
      identifiers: {username: ${q d.bind_username}}
      attrs:
        name: Media directory reader
        type: service_account
        is_active: true
        password: !Env MEDIA_LDAP_PASSWORD
        roles:
          - !KeyOf media-reader-role
    - model: authentik_flows.flow
      id: media-bind-flow
      identifiers: {slug: infrastructure-media-ldap-bind}
      attrs:
        name: Media LDAP bind
        title: Media LDAP bind
        designation: authentication
    - model: authentik_stages_identification.identificationstage
      id: media-identification
      identifiers: {name: infrastructure-media-ldap-identification}
      attrs:
        user_fields: [username]
    - model: authentik_stages_deny.denystage
      id: media-deny
      identifiers: {name: infrastructure-media-ldap-deny}
      attrs:
        deny_message: Too many wrong passwords.
    - model: authentik_stages_password.passwordstage
      id: media-password
      identifiers: {name: infrastructure-media-ldap-password}
      attrs:
        backends: [authentik.core.auth.InbuiltBackend]
        failed_attempts_before_cancel: 1
    - model: authentik_stages_user_login.userloginstage
      id: media-login
      identifiers: {name: infrastructure-media-ldap-login}
    - model: authentik_flows.flowstagebinding
      identifiers: {target: !KeyOf media-bind-flow, stage: !KeyOf media-identification, order: 10}
    # Runs, and so refuses the login, only when the policy below says yes or cannot answer.
    - model: authentik_flows.flowstagebinding
      id: media-deny-binding
      identifiers: {target: !KeyOf media-bind-flow, stage: !KeyOf media-deny, order: 20}
      attrs:
        evaluate_on_plan: false
        re_evaluate_policies: true
    - model: authentik_flows.flowstagebinding
      identifiers: {target: !KeyOf media-bind-flow, stage: !KeyOf media-password, order: 30}
    - model: authentik_flows.flowstagebinding
      identifiers: {target: !KeyOf media-bind-flow, stage: !KeyOf media-login, order: 40}
    # Authentik counts wrong passwords per person and address. Every LDAP login has Caddy's address,
    # so this looks at that count alone: signing in on the web must not make up for guesses here.
    - model: authentik_policies_expression.expressionpolicy
      id: media-too-many-failures
      identifiers: {name: Media LDAP too many wrong passwords}
      attrs:
        expression: |
          from authentik.policies.reputation.models import Reputation
          if request.user.type == "service_account":
              return False
          failures = Reputation.objects.filter(identifier=request.user.username, ip=str(ak_client_ip)).first()
          return bool(failures and failures.score <= -5)
    - model: authentik_policies.policybinding
      identifiers: {target: !KeyOf media-deny-binding, policy: !KeyOf media-too-many-failures, order: 0}
      attrs: {enabled: true, failure_result: true}
    - model: authentik_providers_ldap.ldapprovider
      id: media-provider
      identifiers: {name: Infrastructure media directory}
      attrs:
        authentication_flow: !KeyOf media-bind-flow
        # The LDAP outpost runs the provider's authorization flow as its bind flow.
        authorization_flow: !KeyOf media-bind-flow
        invalidation_flow: !Find [authentik_flows.flow, [slug, default-provider-invalidation-flow]]
        base_dn: ${q d.base_dn}
        bind_mode: direct
        search_mode: direct
        mfa_support: false
      permissions:
        - permission: authentik_providers_ldap.search_full_directory
          role: !KeyOf media-reader-role
    - model: authentik_core.application
      id: media-application
      identifiers: {slug: infrastructure-media-directory}
      attrs:
        name: Media directory
        provider: !KeyOf media-provider
        policy_engine_mode: any
    ${lib.concatStringsSep "\n  " (lib.imap1 (index: name:
      "- {model: authentik_policies.policybinding, identifiers: {target: !KeyOf media-application, group: !Find [authentik_core.group, [name, ${q name}]], order: ${toString index}}, attrs: {enabled: true}}"
    ) groups)}
    - model: authentik_policies.policybinding
      identifiers: {target: !KeyOf media-application, user: !KeyOf media-reader, order: 0}
      attrs: {enabled: true}
    - model: authentik_outposts.outpost
      identifiers: {name: ${q s.access.ldap.outpost_name}}
      attrs:
        type: ldap
        config: {}
        providers:
          - !Find [authentik_providers_ldap.ldapprovider, [name, ${q s.access.ldap.provider_name}]]
          - !KeyOf media-provider
    ${lib.optionalString ((s.apps.mail_directory or null) != null) "      - !Find [authentik_providers_ldap.ldapprovider, [name, Infrastructure mail directory]]"}
''
