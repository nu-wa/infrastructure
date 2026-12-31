{ lib, ... }:
let
  p = import ./parameters.nix;
  members = values: lib.concatStringsSep ", " values;
  metrics = import ../../nix/metrics-ports.nix;
  logGateway = p.infra.monitoring.log_gateway or null;
  logReader = p.infra.monitoring.log_reader or null;
  forwards = p.publicForwards;
  targetPort = rule: if rule.destination_port == null then rule.port else rule.destination_port;
  netbirdPeerForwards = builtins.filter (rule:
    p.infra.netbird.public_candidate_ip != null &&
    rule.destination == p.ip p.infra.networks.wan.address &&
    rule.protocol == "udp" &&
    rule.port == p.infra.netbird.peer_port &&
    targetPort rule == p.infra.netbird.peer_port &&
    publicAddress rule.public_ip == p.infra.netbird.public_candidate_ip
  ) forwards;
  ingressAddress = role: p.ip p.publicIngressAddresses.${role};
  publicAddress = role:
    if role == "primary" then p.ip p.infra.host.public_address
    else p.ip p.infra.host.additional_public_addresses.${role};
  # LDAPS is published only where Caddy has its own public address.
  publicLdap = p.infra.access.ldap.enabled_vms != [ ] && p.infra.host.additional_public_addresses ? caddy;
  internalNetworks = map (nic: nic.cidr) (
    builtins.attrValues (builtins.removeAttrs p.interfaces [ "wan" ])
  );
  hairpinSources = internalNetworks ++ [ p.infra.netbird.overlay_cidr ];
  natForward = rule: ''
    iifname "wan" ip daddr ${ingressAddress rule.public_ip} ${rule.protocol} dport ${toString rule.port} dnat to ${rule.destination}:${toString (targetPort rule)}
  '';
  hairpinForward = rule: ''
    ip saddr { ${members hairpinSources} } ip daddr ${publicAddress rule.public_ip} ${rule.protocol} dport ${toString rule.port} dnat to ${rule.destination}:${toString (targetPort rule)}
  '';
  # The router's own requests, such as NetBird's, to the public addresses.
  ownForward = rule: ''
    ip daddr ${publicAddress rule.public_ip} ${rule.protocol} dport ${toString rule.port} dnat to ${rule.destination}:${toString (targetPort rule)}
  '';
  # The Proxmox page, when Caddy serves it.
  proxmoxPage = "https://${p.infra.proxmox.management_address}:${toString p.infra.host.gui_port}";
  caddyToProxmox = ''iifname "tech" ip saddr ${p.caddy} oifname "mgmt" ip daddr ${p.infra.proxmox.management_address} tcp dport ${toString p.infra.host.gui_port}'';
  servesProxmox = lib.any (route: route.upstream == proxmoxPage) (builtins.attrValues p.infra.caddy.http_routes);
  allowForward = rule: ''
    ct status dnat ip daddr ${rule.destination} ${rule.protocol} dport ${toString (targetPort rule)} accept
  '';
in
{
  networking.firewall.enable = false;
  networking.nftables = {
    enable = true;
    checkRuleset = true;
    flushRuleset = false;
    tables.router-filter = {
      family = "inet";
      content = ''
        set ssh_admins { type ipv4_addr; elements = { ${members ([ p.workstation ] ++ p.infra.router.bootstrap_admin_addresses)} }; }
        set bgp_peers { type ipv4_addr; elements = { ${members p.bgpPeers} }; }
        set service_vips { type ipv4_addr; flags interval; elements = { ${members p.servicePrefixes} }; }
        chain sources {
          iifname "wan" ip saddr { ${members internalNetworks} } drop
          iifname "lan" ip saddr != ${p.interfaces.lan.cidr} drop
          iifname "mgmt" ip saddr != ${p.interfaces.mgmt.cidr} drop
          iifname "tech" ip saddr != ${p.interfaces.tech.cidr} drop
          iifname "k8s" ip saddr != ${p.interfaces.k8s.cidr} ip saddr != @service_vips ip saddr != { ${members p.infra.dns.metrics_sources} } drop
          iifname "services" ip saddr != ${p.interfaces.services.cidr} drop
        }
        chain input {
          type filter hook input priority filter; policy drop;
          iifname "lo" accept
          jump sources
          ct state invalid drop
          ct state established,related accept
          # Only the NetBird peer forward may terminate on the router itself.
          # Established transfers were accepted above; rate-limit new flows only.
          ${lib.concatMapStringsSep "\n" (rule: ''
          iifname "wan" ip daddr ${rule.destination} ${rule.protocol} dport ${toString (targetPort rule)} ct state new limit rate 20/second burst 40 packets accept
          '') netbirdPeerForwards}
          ip protocol icmp icmp type { destination-unreachable, time-exceeded, parameter-problem } accept
          iifname != "wan" ip protocol icmp icmp type echo-request accept
          iifname "mgmt" ip saddr @ssh_admins tcp dport 22 accept
          iifname "${p.infra.netbird.interface}" ip saddr ${p.infra.netbird.overlay_cidr} ip daddr ${p.gateway "mgmt"} udp dport 53 accept
          iifname "${p.infra.netbird.interface}" ip saddr ${p.infra.netbird.overlay_cidr} ip daddr ${p.gateway "mgmt"} tcp dport 53 accept
          iifname "k8s" ip saddr @bgp_peers tcp dport 179 accept
          iifname { "lan", "mgmt", "tech", "k8s", "services" } ip saddr { ${members internalNetworks} } udp dport 123 accept
          iifname { "lan", "mgmt", "tech", "k8s", "services" } ip saddr { ${members internalNetworks} } udp dport 53 accept
          iifname { "lan", "mgmt", "tech", "k8s", "services" } ip saddr { ${members internalNetworks} } tcp dport 53 accept
          iifname "k8s" ip saddr { ${members p.infra.dns.metrics_sources} } tcp dport { ${toString p.infra.dns.metrics_port}, ${toString metrics.node} } accept
        }
        chain forward {
          type filter hook forward priority filter; policy drop;
          jump sources
          ct state invalid drop
          ct state established,related accept
          ip protocol icmp icmp type { destination-unreachable, time-exceeded, parameter-problem } accept
          iifname "mgmt" ip saddr ${p.workstation} accept
          ${lib.concatMapStringsSep "\n" (resource: ''
          iifname "${p.infra.netbird.interface}" ip saddr ${p.infra.netbird.overlay_cidr} ip daddr ${resource.address} ${resource.protocol} dport { ${members (map toString resource.ports)} } accept
          '') (builtins.attrValues p.infra.netbird.resources)}
          iifname "mgmt" ip saddr ${p.workstation} oifname "tech" ip daddr ${p.ip p.infra.authentik.address} tcp dport ${toString p.infra.identity.ssh.port} accept
          iifname "mgmt" ip saddr ${p.workstation} oifname "tech" tcp dport 22 accept
          ${lib.optionalString (builtins.elem "workstation" p.infra.access.ldap.enabled_vms) ''iifname "mgmt" ip saddr ${p.workstation} oifname "tech" ip daddr ${p.caddy} tcp dport ${toString p.infra.access.ldap.port} accept''}
          iifname "mgmt" ip saddr ${p.workstation} oifname "tech" ip daddr ${p.caddy} tcp dport { ${toString p.infra.caddy.https_port}${lib.optionalString (p.infra.caddy.tcp_routes != { }) (", " + members (builtins.attrNames p.infra.caddy.tcp_routes))} } accept
          iifname "mgmt" ip saddr ${p.workstation} oifname "k8s" tcp dport { 6443, 50000 } accept
          iifname "mgmt" ip saddr ${p.workstation} oifname "wan" tcp dport { 80, 443 } accept
          iifname "mgmt" ip saddr ${p.workstation} oifname "wan" udp dport 123 accept
          iifname "k8s" oifname "tech" ip daddr ${p.caddy} tcp dport { ${toString p.infra.caddy.https_port}${lib.optionalString (p.infra.caddy.tcp_routes != { }) (", " + members (builtins.attrNames p.infra.caddy.tcp_routes))} } accept
          ${lib.optionalString (p.caddyListeners != [ ]) ''iifname "k8s" oifname "tech" ip daddr { ${members p.caddyListeners} } tcp dport ${toString p.infra.caddy.https_port} accept''}
          iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "mgmt" ip daddr ${p.infra.proxmox.management_address} tcp dport ${toString metrics.node} accept
          ${lib.concatStringsSep "\n" (lib.mapAttrsToList (role: vm: ''iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "${vm.network}" ip daddr ${p.ip vm.address} tcp dport { ${members (map toString ([ metrics.node ] ++ (metrics.byRole.${role} or [ ])))} } accept'') (builtins.removeAttrs p.infra.vms [ "router" ]))}
          # The metrics exporter reads Proxmox's API, with a read-only token.
          iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "mgmt" ip daddr ${p.infra.proxmox.management_address} tcp dport ${toString p.infra.host.gui_port} accept
          # CrowdSec's web page reads its API, with a login.
          ${lib.optionalString (p.infra.vms ? crowdsec) ''iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "${p.infra.vms.crowdsec.network}" ip daddr ${p.ip p.infra.vms.crowdsec.address} tcp dport 8080 accept''}
          ${lib.optionalString (logGateway != null) ''iifname { "tech", "mgmt" } oifname "k8s" ip daddr ${logGateway} tcp dport 9429 accept''}
          ${lib.optionalString (logReader != null && p.infra.vms ? crowdsec) ''iifname "${p.infra.vms.crowdsec.network}" ip saddr ${p.ip p.infra.vms.crowdsec.address} oifname "k8s" ip daddr ${logReader} tcp dport 8427 accept''}
          ${lib.optionalString (p.infra.vms ? nfs) ''iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "tech" ip daddr ${p.ip p.infra.vms.nfs.address} tcp dport 2049 accept''}
          ${lib.optionalString (p.infra.vms ? forgejo) ''iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "${p.infra.vms.forgejo.network}" ip daddr ${p.ip p.infra.vms.forgejo.address} tcp dport ${toString p.infra.forgejo.http_port} accept''}
          ${lib.optionalString (p.infra.vms ? database) ''iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "tech" ip daddr ${p.ip p.infra.vms.database.address} tcp dport 5432 accept''}
          ${lib.optionalString ((p.infra.database.offsite_repository or null) != null) ''iifname "tech" ip saddr ${p.ip p.infra.vms.database.address} oifname "wan" tcp dport 23 accept''}
          iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "wan" tcp dport { 25, 80, 443 } accept
          # Mailarr reads and sends through the mail servers its users add (IMAP and SMTP).
          iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "wan" tcp dport { 143, 465, 587, 993 } accept
          iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "wan" udp dport 123 accept
          # Certificates are proven through DNS, which is checked at a public resolver.
          iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "wan" meta l4proto { tcp, udp } th dport 53 accept
          # WireGuard to Proton, for the download apps.
          iifname "k8s" ip saddr ${p.interfaces.k8s.cidr} oifname "wan" udp dport 51820 accept
          iifname "tech" ip saddr ${p.interfaces.tech.cidr} oifname "wan" tcp dport { 80, 443 } accept
          iifname "tech" ip saddr ${p.interfaces.tech.cidr} oifname "wan" udp dport 123 accept
          # Caddy proves it owns its names through DNS, and asks a public resolver, not ours, whether the proof is there.
          iifname "tech" ip saddr ${p.caddy} oifname "wan" ip daddr { ${members p.infra.caddy.dns_resolvers} } meta l4proto { tcp, udp } th dport 53 accept
          ${lib.optionalString servesProxmox "${caddyToProxmox} accept"}
          ${lib.concatMapStringsSep "\n" allowForward forwards}
          ${lib.optionalString (p.infra.access.ldap.enabled_vms != [ ]) ''iifname != "wan" ct status dnat ip daddr ${p.caddy} tcp dport ${toString p.infra.access.ldap.port} accept''}
        }
        chain output {
          type filter hook output priority filter; policy accept;
        }
      '';
    };
    tables.router-nat = {
      family = "ip";
      content = ''
        chain output {
          type nat hook output priority dstnat; policy accept;
          ${lib.concatMapStringsSep "\n" ownForward forwards}
          ${lib.optionalString publicLdap ''ip daddr ${publicAddress "caddy"} tcp dport ${toString p.infra.access.ldap.port} dnat to ${p.caddy}:${toString p.infra.access.ldap.port}''}
        }
        chain prerouting {
          type nat hook prerouting priority dstnat; policy accept;
          ${lib.concatMapStringsSep "\n" natForward forwards}
          ${lib.concatMapStringsSep "\n" hairpinForward forwards}
          ${lib.optionalString publicLdap ''ip saddr { ${members hairpinSources} } ip daddr ${publicAddress "caddy"} tcp dport ${toString p.infra.access.ldap.port} dnat to ${p.caddy}:${toString p.infra.access.ldap.port}''}
        }
        chain postrouting {
          type nat hook postrouting priority srcnat; policy accept;
          oifname "wan" ip saddr { ${members internalNetworks} } masquerade
          # The host accepts its page's visitors from the router's address only, and has no route to Caddy.
          ${lib.optionalString servesProxmox "${caddyToProxmox} masquerade"}
          # Hairpin traffic keeps the client address unless it enters and leaves the same
          # interface: only then would the reply skip the router, so only that case is masqueraded.
          ${lib.concatMapStringsSep "\n" (name: ''iifname "${name}" oifname "${name}" ct status dnat masquerade'') (builtins.attrNames (builtins.removeAttrs p.interfaces [ "wan" ]))}
        }
      '';
    };
  };
}
