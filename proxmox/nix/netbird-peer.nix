# NetBird client with its built-in SSH server. Inert until a setup key has been delivered.
# OpenSSH and the recovery keys stay as they are: this path must never be the only way in.
{ ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../generated/configuration.json);
  n = infra.netbird;
  keyFile = n.router_setup_key_file;
in {
  services.netbird.clients.infrastructure = {
    interface = n.interface;
    port = n.peer_port;
    # Its SSH server must switch to the user who signed in, which needs root.
    hardened = false;
    openFirewall = false;
    openInternalFirewall = false;
    environment = {
      NB_MANAGEMENT_URL = "https://${n.hostname}";
      NB_DISABLE_DNS = "true";
    };
    login = { enable = true; setupKeyFile = keyFile; };
    # The login unit does not see the daemon environment, so set this in the client config.
    config.ServerSSHAllowed = true;
  };
  systemd.services.netbird-infrastructure.unitConfig.ConditionFileNotEmpty = keyFile;
  systemd.services.netbird-infrastructure-login.unitConfig.ConditionFileNotEmpty = keyFile;
  # Who may connect is decided by NetBird's access policies.
  networking.firewall.extraInputRules = ''
    iifname "${n.interface}" ip saddr ${n.overlay_cidr} tcp dport { 22, 22022 } accept
  '';
}
