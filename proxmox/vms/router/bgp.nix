{ lib, ... }:
let
  p = import ./parameters.nix;
  exports = if p.bgpExportPrefixes == null then [ ] else p.bgpExportPrefixes;
  prefixLines = name: prefixes: lib.concatStringsSep "\n"
    (lib.imap0 (i: prefix: "ip prefix-list ${name} seq ${toString ((i + 1) * 10)} permit ${prefix}") prefixes);
in
{
  services.frr = {
    bgpd.enable = true;
    config = ''
      ${prefixLines "CILIUM-VIPS" p.servicePrefixes}
      route-map CILIUM-IN permit 10
       match ip address prefix-list CILIUM-VIPS
      exit
      route-map CILIUM-IN deny 100
      exit
      ${prefixLines "ROUTER-EXPORTS" exports}
      ${lib.optionalString (exports != [ ]) ''
      route-map CILIUM-OUT permit 10
       match ip address prefix-list ROUTER-EXPORTS
      exit
      ''}
      route-map CILIUM-OUT deny 100
      exit
      router bgp ${toString p.infra.bgp.router_asn}
       bgp router-id ${p.gateway "services"}
       neighbor CILIUM peer-group
       neighbor CILIUM remote-as ${toString p.infra.bgp.node_asn}
       neighbor CILIUM timers 3 9
       ${lib.concatMapStringsSep "\n " (peer: "neighbor ${peer} peer-group CILIUM") p.bgpPeers}
       address-family ipv4 unicast
        neighbor CILIUM activate
        neighbor CILIUM route-map CILIUM-IN in
        neighbor CILIUM route-map CILIUM-OUT out
        neighbor CILIUM maximum-prefix ${toString (builtins.length p.servicePrefixes)}
        ${lib.concatMapStringsSep "\n  " (prefix: "network ${prefix}") exports}
       exit-address-family
      exit
    '';
  };
}
