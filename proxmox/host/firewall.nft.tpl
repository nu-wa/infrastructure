destroy table inet infrastructure_host
destroy table ip infrastructure_host_nat

table inet infrastructure_host {
    set public_ssh_sources { type ipv4_addr; flags interval; @PUBLIC_SSH_SOURCES@ }
    set public_gui_sources { type ipv4_addr; flags interval; @PUBLIC_GUI_SOURCES@ }
    set recovery_peers { type ipv4_addr; @RECOVERY_PEERS@ }
    chain input {
        type filter hook input priority filter; policy drop;
        iifname "lo" accept
        ct state invalid drop
        iifname "@PUBLIC_BRIDGE@" ip saddr { @INTERNAL_SUBNETS@ } drop
        ct state established,related accept
        ip protocol icmp icmp type { destination-unreachable, time-exceeded, parameter-problem } accept
        ip protocol icmp icmp type echo-request limit rate 5/second accept
        iifname "@PUBLIC_BRIDGE@" ip daddr @PUBLIC_IP@ udp dport @RECOVERY_PORT@ accept
        iifname "@PUBLIC_BRIDGE@" ip daddr @PUBLIC_IP@ ip saddr @public_ssh_sources tcp dport @SSH_PORT@ accept
        iifname "@PUBLIC_BRIDGE@" ip daddr @PUBLIC_IP@ ip saddr @public_gui_sources tcp dport @GUI_PORT@ accept
        iifname "@MANAGEMENT_INTERFACE@" ip saddr @WORKSTATION_IP@ ip daddr @MANAGEMENT_IP@ tcp dport { @SSH_PORT@, @GUI_PORT@ } accept
        iifname "@MANAGEMENT_INTERFACE@" ip saddr @ROUTER_MGMT_IP@ ip daddr @MANAGEMENT_IP@ tcp dport { @SSH_PORT@, @GUI_PORT@ } accept
        iifname "@MANAGEMENT_INTERFACE@" ip saddr @CLUSTER_CIDR@ ip daddr @MANAGEMENT_IP@ tcp dport { 9100, @GUI_PORT@ } accept
        iifname "@RECOVERY_INTERFACE@" ip saddr @recovery_peers ip daddr @RECOVERY_IP@ tcp dport { @SSH_PORT@, @GUI_PORT@ } accept
    }
    chain forward {
        type filter hook forward priority filter; policy drop;
        ct state invalid drop
        iifname "@PUBLIC_BRIDGE@" ip saddr { @INTERNAL_SUBNETS@ } drop
        ct state established,related accept
        @PUBLIC_FORWARD_RULES@
        iifname "@TRANSIT_BRIDGE@" oifname "@PUBLIC_BRIDGE@" ip saddr { @ROUTER_EGRESS_IPS@ } accept
    }
    chain output {
        type filter hook output priority filter; policy accept;
    }
}

table ip infrastructure_host_nat {
    chain prerouting {
        type nat hook prerouting priority dstnat; policy accept;
        @PUBLIC_DNAT_RULES@
    }
    chain output {
        type nat hook output priority dstnat; policy accept;
        @HOST_DNAT_RULES@
    }
    chain postrouting {
        type nat hook postrouting priority srcnat; policy accept;
        oifname "@PUBLIC_BRIDGE@" ip saddr @ROUTER_WAN_IP@ masquerade
    }
}
