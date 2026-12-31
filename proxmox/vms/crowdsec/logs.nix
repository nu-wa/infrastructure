# What CrowdSec reads from the cluster's logs: ksbh, Caddy and Authentik. It asks the log reader
# (flux/victoria-metrics/log-reader.yaml), which shows these three and nothing else. Only new lines
# are read: what is logged while CrowdSec is down is skipped.
{ lib, ... }:
let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
  reader = infra.monitoring.log_reader or null;
  # The reader already limits what there is to see; each query picks its own part of it.
  source = type: query: {
    source = "victorialogs";
    mode = "tail";
    url = "http://${toString reader}:8427/";
    inherit query;
    labels.type = type;
  };
  # ksbh colours its log, and the colour codes are stored with it.
  colour = "%{COLOUR}";
  field = name: value: "${name}${colour}=${colour}${value}";
in
{
  services.crowdsec = lib.mkIf (reader != null) {
    # base-http-scenarios: path probing, sensitive files, bad user agents, backdoor and traversal
    # attempts. They read the http_access-log events that both ksbh and Caddy produce here.
    # http-cve: known exploit paths. Detection only: the record_only profile never bans.
    hub.collections = [
      "crowdsecurity/caddy"
      "crowdsecurity/base-http-scenarios"
      "crowdsecurity/http-cve"
      "firix/authentik"
    ];
    # AI crawlers name themselves in the user agent. Caddy and current ksbh log it; the parser also
    # accepts older ksbh lines without the field.
    settings.scenarios = [{
      type = "trigger";
      name = "home/ai-crawler";
      description = "Declared AI training or search crawler";
      filter = ''evt.Meta.log_type == 'http_access-log' && evt.Meta.http_user_agent matches '(?i)(GPTBot|ChatGPT-User|OAI-SearchBot|ClaudeBot|anthropic-ai|CCBot|PerplexityBot|Bytespider|Amazonbot|meta-externalagent)' '';
      groupby = "evt.Meta.source_ip";
      blackhole = "10m";
      labels = {
        type = "crawler";
        label = "AI crawler";
        service = "http";
        remediation = true;
        confidence = 3;
        spoofable = 0;
        classification = [ "category:crawler" ];
      };
    }];
    settings.acquisitions = [
      (source "ksbh" ''kubernetes.container_name:="ksbh" "request completed"'')
      (source "caddy" ''_HOSTNAME:="caddy" "handled request"'')
      (source "authentik-server" ''_HOSTNAME:="authentik"'')
    ];
    settings.parsers.s01Parse = [{
      name = "home/ksbh-logs";
      description = "ksbh's request log, with and without user_agent";
      filter = "evt.Parsed.program == 'ksbh'";
      onsuccess = "next_stage";
      pattern_syntax = {
        COLOUR = ''(?:\x1b\[[0-9;]*m)*'';
        QUOTED_CONTENT = ''(?:\\.|[^"\\])*'';
      };
      nodes = [
        {
          grok = {
            pattern = lib.concatStringsSep "" [
              "^${colour}%{TIMESTAMP_ISO8601:timestamp}.*request completed .*"
              (field "method" ''"%{WORD:verb}" '') colour
              (field "host" ''"%{QUOTED_CONTENT:target_fqdn}" '') colour
              (field "path" ''"%{QUOTED_CONTENT:request}" '') colour
              (field "user_agent" ''"%{QUOTED_CONTENT:user_agent}" '') colour
              (field "status" "%{NUMBER:status}") ".*"
              (field "client_ip" "%{IP:remote_addr}")
            ];
            apply_on = "message";
            statics = [
              { meta = "http_user_agent"; expression = "evt.Parsed.user_agent"; }
            ];
          };
        }
        {
          grok = {
            pattern = lib.concatStringsSep "" [
              "^${colour}%{TIMESTAMP_ISO8601:timestamp}.*request completed .*"
              (field "method" ''"%{WORD:verb}" '') colour
              (field "host" ''"%{QUOTED_CONTENT:target_fqdn}" '') colour
              (field "path" ''"%{QUOTED_CONTENT:request}" '') colour
              (field "status" "%{NUMBER:status}") ".*"
              (field "client_ip" "%{IP:remote_addr}")
            ];
            apply_on = "message";
            statics = [
              { meta = "http_user_agent"; value = ""; }
            ];
          };
        }
      ];
      statics = [
        { meta = "service"; value = "http"; }
        { meta = "log_type"; value = "http_access-log"; }
        { meta = "source_ip"; expression = "evt.Parsed.remote_addr"; }
        { meta = "http_status"; expression = "evt.Parsed.status"; }
        { meta = "http_path"; expression = "evt.Parsed.request"; }
        { meta = "http_verb"; expression = "evt.Parsed.verb"; }
        { meta = "target_fqdn"; expression = "evt.Parsed.target_fqdn"; }
        { target = "evt.StrTime"; expression = "evt.Parsed.timestamp"; }
      ];
    }];
  };
}
