#!/usr/bin/env bash
# Install or update Cilium and its BGP settings. Needs KUBECONFIG, helm and kubectl.
# Run it right after the Talos bootstrap: nodes stay NotReady until a pod network exists.
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
helm upgrade --install cilium cilium --repo https://helm.cilium.io --version 1.20.6 \
  --namespace kube-system --values "$here/values.yaml"
kubectl -n kube-system rollout status daemonset/cilium --timeout=300s
kubectl -n kube-system rollout status deployment/cilium-operator --timeout=300s
# The operator registers the custom resources shortly after it starts.
for crd in ciliumloadbalancerippools ciliumbgpclusterconfigs ciliumbgppeerconfigs ciliumbgpadvertisements; do
  kubectl wait --for=create "crd/$crd.cilium.io" --timeout=120s
  kubectl wait --for=condition=Established "crd/$crd.cilium.io" --timeout=60s
done
kubectl apply -f "$here/bgp.yaml"
