{ pkgs, settings ? builtins.fromJSON (builtins.readFile ../generated/configuration.json) }:
let
  inherit (pkgs) lib;
  h = settings.host;
  w = h.recovery_wireguard;
  n = settings.networks;
  ip = address: builtins.head (lib.splitString "/" address);
  managementInterface = n.mgmt.bridge + lib.optionalString (n.mgmt.vlan_id != null) ".${toString n.mgmt.vlan_id}";
  joined = values: lib.concatMapStringsSep ", " toString values;
  elements = values: lib.optionalString (values != [ ]) "elements = { ${joined values} };";
  publicIp = role: if role == "primary" then ip h.public_address else ip h.additional_public_addresses.${role};
  ingressIp = role: ip settings.router.public_ingress_addresses.${role};
  logGateway = settings.monitoring.log_gateway or null;
  forwards = settings.router.public_forwards;
  routerEgressIps = lib.unique ([ (ip n.wan.address) ] ++ map ingressIp (builtins.attrNames settings.router.public_ingress_addresses));
  # The recovery keys must work here too: every VM is reached through this host.
  adminAuthorizedKeys = lib.concatStringsSep "\n" (lib.unique
    (settings.access.admin_authorized_keys ++ lib.concatLists (builtins.attrValues settings.access.recovery_authorized_keys))) + "\n";
  publicDnatRules = lib.concatMapStringsSep "\n" (rule: ''
    iifname "${h.public_bridge}" ip daddr ${publicIp rule.public_ip} ${rule.protocol} dport ${toString rule.port} dnat to ${ingressIp rule.public_ip}
  '') forwards;
  # The host holds the public addresses, so its own requests to them never reach the router by themselves.
  hostDnatRules = lib.concatMapStringsSep "\n" (rule: ''
    ip daddr ${publicIp rule.public_ip} ${rule.protocol} dport ${toString rule.port} dnat to ${ingressIp rule.public_ip}
  '') forwards;
  # Starts only behind the firewall. Not "Requires": a restart of nftables, which its package updates
  # do too, would then shut down every VM and the tunnel.
  needsFirewall = ''
    [Unit]
    Wants=nftables.service
    After=nftables.service

    [Service]
    ExecStartPre=/usr/sbin/nft list table inet infrastructure_host
  '';
  publicForwardRules = lib.concatMapStringsSep "\n" (rule: ''
    iifname "${h.public_bridge}" oifname "${n.wan.bridge}" ct status dnat ip daddr ${ingressIp rule.public_ip} ${rule.protocol} dport ${toString rule.port} accept
  '') forwards;
  additionalAddresses = lib.concatMapStringsSep "\n" (address: ''
    post-up ip address replace ${address} dev ${h.public_bridge}
    pre-down ip address del ${address} dev ${h.public_bridge} || true
  '') (builtins.attrValues h.additional_public_addresses);
  values = {
    PVE_NODE_NAME_JSON = builtins.toJSON settings.proxmox.node_name;
    ACCESS_BROKER_USER = settings.proxmox.access_broker_user;
    BOOTSTRAP_JUMP_USER = settings.proxmox.bootstrap_jump_user;
    PUBLIC_NIC = h.public_nic;
    INTERNAL_NIC_STANZA = lib.optionalString (h.internal_nic != null) "\niface ${h.internal_nic} inet manual";
    PUBLIC_BRIDGE = h.public_bridge;
    PUBLIC_ADDRESS = h.public_address;
    PUBLIC_IP = ip h.public_address;
    PUBLIC_ADDITIONAL_ADDRESSES = additionalAddresses;
    PUBLIC_GATEWAY = h.public_gateway;
    TRANSIT_BRIDGE = n.wan.bridge;
    TRANSIT_ADDRESS = "${settings.router.upstream_gateway}/${builtins.elemAt (lib.splitString "/" n.wan.address) 1}";
    ROUTER_WAN_IP = ip n.wan.address;
    ROUTER_EGRESS_IPS = joined routerEgressIps;
    INTERNAL_BRIDGE = n.mgmt.bridge;
    INTERNAL_PORTS = if h.internal_nic == null then "none" else h.internal_nic;
    VLAN_IDS = lib.concatMapStringsSep " " toString (lib.unique (map (nic: nic.vlan_id) (lib.filter (nic: nic.vlan_id != null && nic.bridge == n.mgmt.bridge) (builtins.attrValues n))));
    MANAGEMENT_INTERFACE = managementInterface;
    MANAGEMENT_ADDRESS = "${settings.proxmox.management_address}/${builtins.elemAt (lib.splitString "/" n.mgmt.cidr) 1}";
    MANAGEMENT_IP = settings.proxmox.management_address;
    MANAGEMENT_GATEWAY = ip n.mgmt.address;
    CLUSTER_CIDR = n.k8s.cidr;
    # Without these, answers to the cluster's metrics requests would leave through the public interface.
    CLUSTER_ROUTES = lib.concatMapStringsSep "\n" (cidr: "    post-up ip route replace ${cidr} via ${ip n.mgmt.address}") [ n.k8s.cidr n.services.cidr ];
    WORKSTATION_IP = ip settings.vms.workstation.address;
    ROUTER_MGMT_IP = ip n.mgmt.address;
    NETBIRD_OVERLAY = settings.netbird.overlay_cidr;
    PUBLIC_SSH_SOURCES = elements h.public_ssh_sources;
    PUBLIC_GUI_SOURCES = elements h.public_gui_sources;
    RECOVERY_INTERFACE = w.interface;
    RECOVERY_PEERS = elements (map (peer: peer.address) w.peers);
    RECOVERY_IP = ip w.address;
    RECOVERY_PORT = toString w.port;
    INTERNAL_SUBNETS = joined (lib.unique ([ w.cidr settings.netbird.overlay_cidr ] ++ map (nic: nic.cidr) (builtins.attrValues n)));
    PUBLIC_DNAT_RULES = publicDnatRules;
    HOST_DNAT_RULES = hostDnatRules;
    PUBLIC_FORWARD_RULES = publicForwardRules;
    SSH_PORT = toString settings.proxmox.ssh_port;
    GUI_PORT = toString h.gui_port;
  };
  render = file: builtins.replaceStrings (map (name: "@${name}@") (builtins.attrNames values)) (builtins.attrValues values) (builtins.readFile file);
  interfaces = render ./interfaces.tpl;
  firewall = render ./firewall.nft.tpl;
  wireguard = ''
    [Interface]
    Address = ${w.address}
    ListenPort = ${toString w.port}
    PreUp = test -s ${lib.escapeShellArg w.private_key_file}
    PostUp = wg set %i private-key ${lib.escapeShellArg w.private_key_file}
    ${lib.concatMapStringsSep "\n" (peer: ''
      [Peer]
      PublicKey = ${peer.public_key}
      AllowedIPs = ${peer.address}/32
    '') w.peers}
  '';
  files = {
    "permissions.json" = builtins.readFile ./permissions.json;
    "admin-authorized-keys" = adminAuthorizedKeys;
    "install-admin-ssh-keys.sh" = builtins.readFile ./install-admin-ssh-keys.sh;
    "install-tofu-access.sh" = render ./install-tofu-access.sh;
    "broker-shell.sh" = builtins.readFile ./broker-shell.sh;
    "etc/ssh/sshd_config.d/15-infrastructure-access.conf" = ''
      Match User ${settings.proxmox.access_broker_user}
        AuthenticationMethods publickey
        PasswordAuthentication no
        KbdInteractiveAuthentication no
        AllowAgentForwarding no
        AllowTcpForwarding no
        DisableForwarding yes
        X11Forwarding no
        PermitTunnel no
        PermitTTY no
        ForceCommand /usr/local/libexec/infrastructure/broker-shell.sh
        AuthorizedKeysFile /etc/ssh/authorized_keys.d/${settings.proxmox.access_broker_user}
      Match all
      Match User ${settings.proxmox.bootstrap_jump_user}
        AuthenticationMethods publickey
        PasswordAuthentication no
        KbdInteractiveAuthentication no
        AllowAgentForwarding no
        AllowTcpForwarding local
        AllowStreamLocalForwarding no
        MaxSessions 0
        PermitOpen ${ip settings.vms.workstation.address}:22 ${ip n.mgmt.address}:22 127.0.0.1:8006
        X11Forwarding no
        PermitTunnel no
        PermitTTY no
        ForceCommand /usr/bin/false
        AuthorizedKeysFile /etc/ssh/authorized_keys.d/${settings.proxmox.bootstrap_jump_user}
      Match all
    '';
    "etc/systemd/system/infrastructure-tofu-access-expire.service" = ''
      [Unit]
      Description=Remove expired OpenTofu API leases
      [Service]
      Type=oneshot
      ExecStart=/usr/local/libexec/infrastructure/infra broker expire
    '';
    "etc/systemd/system/infrastructure-tofu-access-expire.timer" = ''
      [Unit]
      Description=Clean up expired OpenTofu API identities
      [Timer]
      OnBootSec=1min
      OnUnitActiveSec=1min
      [Install]
      WantedBy=timers.target
    '';
    "etc/network/interfaces" = interfaces;
    "etc/nftables.d/50-infrastructure.nft" = firewall;
    "etc/nftables.conf" = ''
      #!/usr/sbin/nft -f
      include "/etc/nftables.d/50-infrastructure.nft"
    '';
    "etc/sysctl.d/90-infrastructure.conf" = ''
      net.ipv4.ip_forward = 1
      net.ipv4.conf.all.send_redirects = 0
      net.ipv4.conf.default.send_redirects = 0
      net.ipv4.conf.all.accept_redirects = 0
      net.ipv4.conf.default.accept_redirects = 0
      -net.bridge.bridge-nf-call-iptables = 0
      -net.bridge.bridge-nf-call-ip6tables = 0
    '';
    "etc/wireguard/${w.interface}.conf" = wireguard;
    "etc/ssh/sshd_config.d/10-infrastructure.conf" = ''
      Port ${toString settings.proxmox.ssh_port}
      PasswordAuthentication no
      KbdInteractiveAuthentication no
      PermitRootLogin prohibit-password
      AllowAgentForwarding no
    '';
    "etc/systemd/system/nftables.service.d/10-infrastructure.conf" = ''
      [Unit]
      Before=pve-guests.service wg-quick@${w.interface}.service

      [Service]
      ExecStop=
    '';
    "etc/systemd/system/pve-guests.service.d/10-firewall.conf" = needsFirewall;
    "etc/systemd/system/wg-quick@${w.interface}.service.d/10-firewall.conf" = needsFirewall;
    "etc/systemd/journal-upload.conf" = ''
      [Upload]
      ${lib.optionalString (logGateway != null) "URL=http://${logGateway}:9429/insert/journald"}
    '';
    "etc/systemd/system/systemd-journal-upload.service.d/10-infrastructure.conf" = ''
      [Unit]
      StartLimitIntervalSec=0

      [Service]
      Restart=always
      RestartSec=30s
    '';
    "etc/resolv.conf" = lib.concatMapStringsSep "\n" (resolver: "nameserver ${resolver}") h.dns_resolvers + "\n";
    "recovery-client.conf.example" = ''
      [Interface]
      PrivateKey = REPLACE_LOCALLY
      Address = ${(builtins.head w.peers).address}/32

      [Peer]
      PublicKey = REPLACE_WITH_HOST_PUBLIC_KEY
      Endpoint = ${ip h.public_address}:${toString w.port}
      AllowedIPs = ${ip w.address}/32
      PersistentKeepalive = 25
    '';
  };
in
{
  inherit interfaces firewall wireguard files;
  package = pkgs.runCommand "proxmox-host" { } (lib.concatStringsSep "\n" (lib.mapAttrsToList (name: text: ''
    mkdir -p "$out/${builtins.dirOf name}"
    cp ${pkgs.writeText (builtins.baseNameOf name) text} "$out/${name}"
  '') files));
}
