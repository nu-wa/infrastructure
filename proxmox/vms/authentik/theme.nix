# The look of ksbh (theme/README.md): Authentik serves ./theme, and this blueprint points its brand to it.
# Authentik keeps the values in its database: to undo the look, set them back here before removing this.
{ pkgs }:
let
  inherit (pkgs) lib;
  # Files from the Nix store are all dated 1970, and browsers would keep them for years: a changed file
  # needs a new address.
  address = file: "/static/dist/theme/${file}?${builtins.substring 0 12 (builtins.hashFile "sha256" (./theme + "/${file}"))}";
  css = builtins.replaceStrings [ "/static/dist/theme/page.css" ] [ (address "page.css") ] (builtins.readFile ./theme/brand.css);
  # Answered by Caddy (vms/caddy/compose.nix), not by Authentik.
  mouse = "/static/dist/theme/mouse";
  # Authentik shows a frame only in its sidebar layouts; page.css puts the card back in the middle.
  # Without the frame the same sky is there, only the mouse does nothing.
  flow = slug: ''
    - model: authentik_flows.flow
      identifiers: {slug: ${slug}}
      conditions: [!Find [authentik_flows.flow, [slug, ${slug}]]]
      attrs: {layout: sidebar_left_frame_background, background: ${mouse}}
  '';
  indent = block: lib.concatMapStrings (line: "  ${line}\n") (lib.filter (line: line != "") (lib.splitString "\n" block));
in
{
  inherit address mouse;
  blueprint = pkgs.writeText "theme.yaml" (''
    version: 1
    metadata:
      name: Infrastructure theme
    entries:
      - model: authentik_blueprints.metaapplyblueprint
        attrs:
          identifiers: {name: Default - Brand}
          required: false
      - model: authentik_brands.brand
        identifiers: {default: true}
        attrs:
          branding_custom_css: ${builtins.toJSON css}
          branding_default_flow_background: ${address "scene.svg"}
          attributes: {settings: {theme: {base: automatic}}}
  '' + lib.concatMapStrings (slug: indent (flow slug)) [
    "default-authentication-flow"
    "default-authenticator-static-setup"
    "default-authenticator-totp-setup"
    "default-authenticator-webauthn-setup"
    "default-invalidation-flow"
    "default-password-change"
    "default-provider-authorization-explicit-consent"
    "default-provider-authorization-implicit-consent"
    "default-provider-invalidation-flow"
    "default-recovery-flow"
    "homelab-invite-friends"
    "homelab-invite-family"
  ]);
}
