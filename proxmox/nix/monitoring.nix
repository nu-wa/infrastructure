# Metrics for the cluster to collect, and the journal shipped to its log gateway. Containers log
# to the journal too (Docker and Podman both), so nothing else has to be collected.
{ role }:
{ config, lib, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../generated/configuration.json);
  ports = import ./metrics-ports.nix;
  extra = ports.byRole.${role} or [ ];
  all = lib.concatMapStringsSep ", " toString ([ ports.node ] ++ extra);
  cluster = infra.networks.k8s.cidr;
  gateway = infra.monitoring.log_gateway or null;
in
{
  services.prometheus.exporters.node = {
    enable = true;
    port = ports.node;
    enabledCollectors = [ "systemd" ];
  };

  services.cadvisor = lib.mkIf (builtins.elem 9101 extra) {
    enable = true;
    listenAddress = "0.0.0.0";
    port = 9101;
    extraOptions = [
      "--docker_only=true"
      "--store_container_labels=false"
      "--housekeeping_interval=15s"
      # Docker runs a containerd of its own, and without it cAdvisor finds no containers.
      "--containerd=/run/docker/containerd/containerd.sock"
    ];
  };
  # It looks for Docker only once, when it starts.
  systemd.services.cadvisor = lib.mkIf (builtins.elem 9101 extra) {
    after = [ "docker.service" ];
    requires = [ "docker.service" ];
  };

  networking.firewall.extraInputRules = "ip saddr ${cluster} tcp dport { ${all} } accept";
  # Ports published by Docker bypass the firewall above, so refuse other sources before Docker.
  networking.nftables.tables.metrics-guard = {
    family = "inet";
    content = ''
      chain prerouting {
        type filter hook prerouting priority raw; policy accept;
        iifname != "lo" fib daddr type local ip saddr != ${cluster} tcp dport { ${all} } drop
      }
    '';
  };

  # The journal itself is the buffer: after an outage this continues where it stopped.
  services.journald.upload = lib.mkIf (gateway != null) {
    enable = true;
    settings.Upload.URL = "http://${gateway}:9429/insert/journald";
  };
  systemd.services.systemd-journal-upload = lib.mkIf (gateway != null) {
    after = [ "network-online.target" ];
    wants = [ "network-online.target" ];
    startLimitIntervalSec = 0;
    serviceConfig.RestartSec = lib.mkForce "30s";
  };
}
