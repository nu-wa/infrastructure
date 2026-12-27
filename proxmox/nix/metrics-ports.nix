# Which ports each VM offers metrics on. The router lets the cluster reach exactly these, and
# each VM refuses them to everyone else. The cluster's list of targets is "inlineScrapeConfig" in
# flux/victoria-metrics/k8s-stack/helm-release.yaml.
let
  docker = [ 9101 ]; # cAdvisor: CPU and memory per container
in
{
  node = 9100;
  byRole = {
    database = [ 9187 ];
    authentik = [ 9300 9301 ];
    caddy = docker ++ [ 9102 ];
    crowdsec = [ 6060 ];
    garage = docker ++ [ 3903 ];
    forgejo = docker;
    runner = docker;
    harbor = docker ++ [ 9090 ];
  };
}
