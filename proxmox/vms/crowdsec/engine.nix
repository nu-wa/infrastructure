# CrowdSec itself, apart from the VM it runs on, so it can be booted on its own in a test.
{ config, ... }:
{
  # A reload runs alongside the setup that installs new collections, and finishes first: the engine
  # would run on without them. A restart waits for the setup.
  systemd.services.crowdsec.restartTriggers = [ (builtins.toJSON config.services.crowdsec.hub) ];

  services.crowdsec = {
    enable = true;
    hub.collections = [ "crowdsecurity/linux" ];
    settings = {
      acquisitions = [
        {
          source = "journalctl";
          journalctl_filter = [ "_SYSTEMD_UNIT=sshd.service" ];
          labels.type = "syslog";
        }
      ];
      # Keep detections and alerts, but never ban: one profile with no decisions. CrowdSec refuses
      # to start with no profile at all, and the module's default profiles ban addresses.
      profiles = [
        { name = "record_only"; filters = [ "Alert.Remediation == true" ]; decisions = [ ]; on_success = "break"; }
      ];
      # No online_client credentials: stays local, with no community lists or log sharing.
      config.api = {
        server.enable = true;
        # Beyond the VM itself only the cluster gets here (configuration.nix), and needs a login.
        server.listen_uri = "0.0.0.0:8080";
      };
      config.prometheus = { enabled = true; level = "full"; listen_addr = "0.0.0.0"; listen_port = 6060; };
    };
  };
}
