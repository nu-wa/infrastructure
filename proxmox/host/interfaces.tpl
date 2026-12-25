auto lo
iface lo inet loopback

iface @PUBLIC_NIC@ inet manual
@INTERNAL_NIC_STANZA@

auto @PUBLIC_BRIDGE@
iface @PUBLIC_BRIDGE@ inet static
    address @PUBLIC_ADDRESS@
    gateway @PUBLIC_GATEWAY@
    bridge-ports @PUBLIC_NIC@
    bridge-stp off
    bridge-fd 0
@PUBLIC_ADDITIONAL_ADDRESSES@

auto @TRANSIT_BRIDGE@
iface @TRANSIT_BRIDGE@ inet static
    address @TRANSIT_ADDRESS@
    bridge-ports none
    bridge-stp off
    bridge-fd 0

auto @INTERNAL_BRIDGE@
iface @INTERNAL_BRIDGE@ inet manual
    bridge-ports @INTERNAL_PORTS@
    bridge-stp off
    bridge-fd 0
    bridge-vlan-aware yes
    bridge-vids @VLAN_IDS@

auto @MANAGEMENT_INTERFACE@
iface @MANAGEMENT_INTERFACE@ inet static
    address @MANAGEMENT_ADDRESS@
@CLUSTER_ROUTES@
