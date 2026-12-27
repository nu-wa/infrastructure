{ pkgs, settings ? builtins.fromJSON (builtins.readFile ../../generated/configuration.json) }:
let
  inherit (pkgs) lib;
  k = settings.identity.kubernetes;
  issuer = "https://${settings.authentik.public_hostname}/application/o/${k.slug}/";
  gateway = builtins.head (lib.splitString "/" settings.networks.k8s.address);
  apiHostname = lib.removeSuffix ":6443" (lib.removePrefix "https://" k.endpoint);
  # Talos 1.14 takes one YAML document per concern. JSON is valid YAML, so each document is
  # written as JSON and the documents are joined with "---".
  documents = docs: lib.concatMapStringsSep "\n---\n" builtins.toJSON docs + "\n";
  document = kind: fields: { apiVersion = "v1alpha1"; inherit kind; } // fields;
  nodePatches = lib.mapAttrs (name: node: documents [
    {
      cluster.adminKubeconfig.certLifetime = k.admin_certificate_lifetime;
      machine.network.interfaces = [ {
        deviceSelector.hardwareAddr = node.mac;
        dhcp = false;
        addresses = [ "${node.address}/${builtins.elemAt (lib.splitString "/" settings.networks.k8s.cidr) 1}" ];
        vip.ip = settings.talos.control_plane_vip;
        routes = [ { network = "0.0.0.0/0"; inherit gateway; } ];
      } ];
    }
    (document "UnattendedInstallConfig" {
      installer.image = settings.talos.installer_image;
      provisioning = { diskSelector.match = ''disk.dev_path == "${settings.talos.install_disk}"''; wipe = false; };
    })
    (document "HostnameConfig" { auto = "off"; hostname = name; })
    (document "ResolverConfig" { nameservers = [ { address = gateway; } ]; })
    # Plain NTP: the default servers use NTS, whose port the router does not let out, and a node
    # waits for the time before it does anything else.
    (document "TimeSyncConfig" { ntp.servers = [ "pool.ntp.org" ]; })
    (document "KubeNetworkConfig" {
      podSubnets = [ settings.talos.pod_cidr ];
      serviceSubnets = [ settings.talos.service_cidr ];
    })
    (document "KubeAuthenticationConfig" {
      configuration = {
        anonymous = { enabled = true; conditions = map (path: { inherit path; }) [ "/livez" "/readyz" "/healthz" ]; };
        jwt = [ {
          issuer = { url = issuer; audiences = [ k.client_id ]; };
          claimMappings = {
            username = { claim = "sub"; prefix = k.username_prefix; };
            groups = { claim = "groups"; prefix = k.groups_prefix; };
          };
        } ];
      };
    })
  ]) settings.talos.nodes;
  generate = ''
    #!/usr/bin/env bash
    # Usage: generate-configs <output-directory>. Keep the output private: it holds cluster keys.
    set -euo pipefail
    umask 077
    here=$(dirname "$(readlink -f "$0")")
    out=''${1:?output directory}
    mkdir -p "$out"
    [ -f "$out/secrets.yaml" ] || talosctl gen secrets -o "$out/secrets.yaml"
    talosctl gen config ${lib.escapeShellArg k.cluster_name} ${lib.escapeShellArg k.endpoint} \
      --kubernetes-version 1.36.8 \
      --with-secrets "$out/secrets.yaml" --output-dir "$out" --force \
      --additional-sans ${lib.escapeShellArg "${apiHostname},${settings.talos.control_plane_vip}"} \
      --config-patch @"$here/longhorn.yaml" \
      --config-patch @"$here/control-plane-workloads.yaml" \
      --config-patch @"$here/control-plane-metrics.yaml" \
      --config-patch @"$here/no-flannel.yaml"
    for node in ${lib.escapeShellArgs (builtins.attrNames settings.talos.nodes)}; do
      talosctl machineconfig patch "$out/controlplane.yaml" --patch @"$here/$node-patch.yaml" -o "$out/$node.yaml"
      talosctl validate --mode metal -c "$out/$node.yaml"
    done
  '';
  rbac = {
    apiVersion = "v1";
    kind = "List";
    items = [ {
      apiVersion = "rbac.authorization.k8s.io/v1";
      kind = "ClusterRoleBinding";
      metadata.name = "authentik-administrators";
      roleRef = { apiGroup = "rbac.authorization.k8s.io"; kind = "ClusterRole"; name = "cluster-admin"; };
      subjects = [ { apiGroup = "rbac.authorization.k8s.io"; kind = "Group"; name = "${k.groups_prefix}${settings.identity.groups.administrators}"; } ];
    } ] ++ lib.concatMap (namespace: [ {
      apiVersion = "rbac.authorization.k8s.io/v1";
      kind = "Role";
      metadata = { inherit namespace; name = "authentik-observer"; };
      rules = [
        { apiGroups = [ "" ]; resources = [ "pods" "services" "events" ]; verbs = [ "get" "list" "watch" ]; }
        { apiGroups = [ "apps" ]; resources = [ "deployments" "statefulsets" "daemonsets" "replicasets" ]; verbs = [ "get" "list" "watch" ]; }
      ];
    } {
      apiVersion = "rbac.authorization.k8s.io/v1";
      kind = "RoleBinding";
      metadata = { inherit namespace; name = "authentik-observer"; };
      roleRef = { apiGroup = "rbac.authorization.k8s.io"; kind = "Role"; name = "authentik-observer"; };
      subjects = [ { apiGroup = "rbac.authorization.k8s.io"; kind = "Group"; name = "${k.groups_prefix}${settings.identity.groups.technical}"; } ];
    } ]) k.technical_namespaces;
  };
  login = ''
    #!/usr/bin/env bash
    set -euo pipefail
    : "''${KUBECONFIG:?Set KUBECONFIG to a separate personal kubeconfig containing the cluster CA and endpoint}"
    kubectl config set-credentials authentik \
      --exec-api-version=client.authentication.k8s.io/v1 \
      --exec-interactive-mode=IfAvailable \
      --exec-command=kubectl \
      --exec-arg=oidc-login --exec-arg=get-token \
      --exec-arg=${lib.escapeShellArg "--oidc-issuer-url=${issuer}"} \
      --exec-arg=${lib.escapeShellArg "--oidc-client-id=${k.client_id}"} \
      --exec-arg=--oidc-extra-scope=groups \
      --exec-arg=${lib.escapeShellArg "--listen-address=${lib.removeSuffix "/" (lib.removePrefix "http://" k.redirect_uri)}"} \
      --exec-arg=${lib.escapeShellArg "--oidc-redirect-url=${k.redirect_uri}"}
    kubectl config set-context authentik --cluster=${lib.escapeShellArg k.cluster_name} --user=authentik
    kubectl config use-context authentik
  '';
in {
  inherit rbac nodePatches;
  package = pkgs.runCommand "talos-access" { } ''
    mkdir -p "$out"
    cp ${pkgs.writeText "rbac.json" (builtins.toJSON rbac)} "$out/rbac.json"
    cp ${./longhorn.yaml} "$out/longhorn.yaml"
    cp ${./control-plane-workloads.yaml} "$out/control-plane-workloads.yaml"
    cp ${./no-flannel.yaml} "$out/no-flannel.yaml"
    ${lib.concatStringsSep "\n" (lib.mapAttrsToList (name: text: ''
      cp ${pkgs.writeText "${name}-patch.yaml" text} "$out/${name}-patch.yaml"
    '') nodePatches)}
    cp ${pkgs.writeText "generate-configs" generate} "$out/generate-configs"
    chmod +x "$out/generate-configs"
    cp ${pkgs.writeText "configure-kubectl" login} "$out/configure-kubectl"
    chmod +x "$out/configure-kubectl"
  '';
}
