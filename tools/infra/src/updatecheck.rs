//! `infra update-check`: static checks on the Flux manifests that run on every pull request, so a
//! version bump or edit that leaves a port, probe or policy out of step fails before the merge.
//!
//! Nothing here talks to a cluster. Every YAML file under `flux/` must parse. Then, per namespace,
//! the workloads' declared container ports are compared with:
//! - the ports that NetworkPolicies and CiliumNetworkPolicies allow to the pods they select,
//! - the Service target ports,
//! - named ports used by probes, and
//! - `*LISTEN*`/`*PORT*` environment variables that hold a port.
//!
//! Workloads that declare no ports at all, and pods that no manifest here defines (Helm charts), are
//! not checked: there is nothing to compare.
use anyhow::{Context, Result};
use serde_yaml::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
struct Workload {
    file: String,
    name: String,
    namespace: String,
    labels: BTreeMap<String, String>,
    /// (name, number) of every declared container port.
    ports: Vec<(String, u64)>,
    probes: Vec<(String, Value)>,
    listen_env: Vec<(String, u64)>,
}

fn text<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(value, |v, key| v.get(*key))?.as_str()
}

fn labels(value: Option<&Value>) -> BTreeMap<String, String> {
    value
        .and_then(Value::as_mapping)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.as_str()?.trim_start_matches("k8s:").to_string(), v.as_str()?.to_string())))
        .collect()
}

fn matches(selector: &BTreeMap<String, String>, pod: &BTreeMap<String, String>) -> bool {
    selector.iter().all(|(k, v)| pod.get(k) == Some(v))
}

fn port_number(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn workload(file: &str, doc: &Value) -> Option<Workload> {
    let kind = text(doc, &["kind"])?;
    let template = match kind {
        "Deployment" | "StatefulSet" | "DaemonSet" => doc.get("spec")?.get("template")?,
        "Pod" => doc,
        _ => return None,
    };
    let mut w = Workload {
        file: file.to_string(),
        name: text(doc, &["metadata", "name"])?.to_string(),
        namespace: text(doc, &["metadata", "namespace"]).unwrap_or_default().to_string(),
        labels: labels(template.get("metadata").and_then(|m| m.get("labels"))),
        ..Default::default()
    };
    let containers = template.get("spec")?.get("containers")?.as_sequence()?;
    for container in containers {
        for port in container.get("ports").and_then(Value::as_sequence).into_iter().flatten() {
            if let Some(number) = port.get("containerPort").and_then(port_number) {
                w.ports.push((text(port, &["name"]).unwrap_or_default().to_string(), number));
            }
        }
        for probe in ["readinessProbe", "livenessProbe", "startupProbe"] {
            if let Some(p) = container.get(probe) {
                w.probes.push((probe.to_string(), p.clone()));
            }
        }
        for env in container.get("env").and_then(Value::as_sequence).into_iter().flatten() {
            let name = text(env, &["name"]).unwrap_or_default();
            if name.contains("LISTEN") || name.ends_with("_PORT") {
                // ":8080", "0.0.0.0:8080" or "8080"
                let value = text(env, &["value"]).unwrap_or_default();
                if let Ok(port) = value.rsplit(':').next().unwrap_or_default().parse::<u64>() {
                    w.listen_env.push((name.to_string(), port));
                }
            }
        }
    }
    Some(w)
}

fn declares(w: &Workload, port: &Value) -> bool {
    match port {
        Value::String(name) if name.parse::<u64>().is_err() => w.ports.iter().any(|(n, _)| n == name),
        other => port_number(other).is_some_and(|n| w.ports.iter().any(|(_, p)| *p == n)),
    }
}

/// The problems in a set of (file, document) pairs.
fn check(docs: &[(String, Value)]) -> Vec<String> {
    let workloads: Vec<Workload> = docs.iter().filter_map(|(file, doc)| workload(file, doc)).collect();
    let mut problems = Vec::new();
    // Workloads that declare ports and match the selector in a namespace.
    let selected = |namespace: &str, selector: &BTreeMap<String, String>| -> Vec<&Workload> {
        workloads.iter().filter(|w| w.namespace == namespace && !w.ports.is_empty() && matches(selector, &w.labels)).collect()
    };

    for w in &workloads {
        for (variable, port) in &w.listen_env {
            if !w.ports.is_empty() && !w.ports.iter().any(|(_, p)| p == port) {
                problems.push(format!("{}: {} `{}` sets {variable}={port}, which is not one of its container ports", w.file, w.name, w.name));
            }
        }
        for (kind, probe) in &w.probes {
            for handler in ["httpGet", "tcpSocket", "grpc"] {
                if let Some(Value::String(name)) = probe.get(handler).and_then(|h| h.get("port")) {
                    if name.parse::<u64>().is_err() && !w.ports.iter().any(|(n, _)| n == name) {
                        problems.push(format!("{}: {} {kind} uses the port name `{name}`, which no container declares", w.file, w.name));
                    }
                }
            }
        }
    }

    for (file, doc) in docs {
        let namespace = text(doc, &["metadata", "namespace"]).unwrap_or_default();
        let name = text(doc, &["metadata", "name"]).unwrap_or_default();
        match text(doc, &["kind"]) {
            Some("NetworkPolicy") => {
                let selector = labels(doc.get("spec").and_then(|s| s.get("podSelector")).and_then(|p| p.get("matchLabels")));
                let pods = selected(namespace, &selector);
                for rule in doc.get("spec").and_then(|s| s.get("ingress")).and_then(Value::as_sequence).into_iter().flatten() {
                    for port in rule.get("ports").and_then(Value::as_sequence).into_iter().flatten() {
                        let Some(number) = port.get("port") else { continue };
                        if !pods.is_empty() && !pods.iter().any(|w| declares(w, number)) {
                            problems.push(format!("{file}: NetworkPolicy {name} allows port {number:?}, but {} do not declare it", pod_names(&pods)));
                        }
                    }
                }
            }
            Some("CiliumNetworkPolicy") => {
                let spec = doc.get("spec");
                let selector = labels(spec.and_then(|s| s.get("endpointSelector")).and_then(|p| p.get("matchLabels")));
                let pods = selected(namespace, &selector);
                for rule in spec.and_then(|s| s.get("ingress")).and_then(Value::as_sequence).into_iter().flatten() {
                    for to in rule.get("toPorts").and_then(Value::as_sequence).into_iter().flatten() {
                        for port in to.get("ports").and_then(Value::as_sequence).into_iter().flatten() {
                            let Some(number) = port.get("port") else { continue };
                            if !pods.is_empty() && !pods.iter().any(|w| declares(w, number)) {
                                problems.push(format!("{file}: CiliumNetworkPolicy {name} allows port {number:?}, but {} do not declare it", pod_names(&pods)));
                            }
                        }
                    }
                }
            }
            Some("Service") => {
                let selector = labels(doc.get("spec").and_then(|s| s.get("selector")));
                if selector.is_empty() {
                    continue;
                }
                let pods = selected(namespace, &selector);
                for port in doc.get("spec").and_then(|s| s.get("ports")).and_then(Value::as_sequence).into_iter().flatten() {
                    // targetPort defaults to port.
                    let Some(target) = port.get("targetPort").or_else(|| port.get("port")) else { continue };
                    if !pods.is_empty() && !pods.iter().any(|w| declares(w, target)) {
                        problems.push(format!("{file}: Service {name} targets port {target:?}, but {} do not declare it", pod_names(&pods)));
                    }
                }
            }
            Some("VMRule") => {
                for group in doc
                    .get("spec")
                    .and_then(|s| s.get("groups"))
                    .and_then(Value::as_sequence)
                    .into_iter()
                    .flatten()
                {
                    for rule in group
                        .get("rules")
                        .and_then(Value::as_sequence)
                        .into_iter()
                        .flatten()
                    {
                        let name = text(rule, &["alert"])
                            .or_else(|| text(rule, &["record"]))
                            .unwrap_or("unnamed");
                        if rule.get("alert").is_none() && rule.get("record").is_none() {
                            problems.push(format!(
                                "{file}: VMRule {name} has neither alert nor record"
                            ));
                        }
                        if text(rule, &["expr"]).is_none() {
                            problems.push(format!("{file}: VMRule {name} has no expr"));
                        }
                        if rule.get("alert").is_some() {
                            if text(rule, &["labels", "severity"]).is_none() {
                                problems.push(format!("{file}: VMRule {name} has no severity"));
                            }
                            if text(rule, &["annotations", "summary"]).is_none() {
                                problems.push(format!("{file}: VMRule {name} has no summary"));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    problems.sort();
    problems.dedup();
    problems
}

fn pod_names(pods: &[&Workload]) -> String {
    pods.iter().map(|w| format!("`{}` ({})", w.name, w.file)).collect::<Vec<_>>().join(", ")
}

fn yaml_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            yaml_files(&path, out)?;
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("yaml" | "yml")) {
            out.push(path);
        }
    }
    Ok(())
}

/// Parse every document of every YAML file; unparseable files are problems, not panics.
type Loaded = (Vec<(String, Value)>, Vec<String>);

fn load(root: &Path) -> Result<Loaded> {
    let mut files = Vec::new();
    yaml_files(&root.join("flux"), &mut files)?;
    files.sort();
    let (mut docs, mut problems) = (Vec::new(), Vec::new());
    for path in files {
        let name = path.strip_prefix(root).unwrap_or(&path).display().to_string();
        let content = std::fs::read_to_string(&path).with_context(|| format!("read {name}"))?;
        for document in serde_yaml::Deserializer::from_str(&content) {
            match <Value as serde::Deserialize>::deserialize(document) {
                Ok(Value::Null) => {}
                Ok(value) => docs.push((name.clone(), value)),
                Err(error) => {
                    problems.push(format!("{name}: not valid YAML: {error}"));
                    break;
                }
            }
        }
    }
    Ok((docs, problems))
}

pub fn run(root: &Path) -> Result<()> {
    let (docs, mut problems) = load(root)?;
    problems.extend(check(&docs));
    if problems.is_empty() {
        println!("{} manifests checked: ports, probes and policies agree", docs.len());
        return Ok(());
    }
    for problem in &problems {
        eprintln!("- {problem}");
    }
    anyhow::bail!("{} problems in the manifests", problems.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn docs(text: &str) -> Vec<(String, Value)> {
        serde_yaml::Deserializer::from_str(text)
            .map(|d| ("flux/app/app.yaml".to_string(), <Value as serde::Deserialize>::deserialize(d).unwrap()))
            .collect()
    }

    const APP: &str = "
kind: Deployment
metadata: {name: app, namespace: demo}
spec:
  template:
    metadata: {labels: {app.kubernetes.io/name: app}}
    spec:
      containers:
        - name: app
          env: [{name: APP_LISTEN_HTTP, value: ':8080'}]
          ports: [{name: http, containerPort: 8080}]
          readinessProbe: {httpGet: {path: /health, port: http}}
---
kind: NetworkPolicy
metadata: {name: app, namespace: demo}
spec:
  podSelector: {matchLabels: {app.kubernetes.io/name: app}}
  ingress: [{ports: [{protocol: TCP, port: 8080}]}]
---
kind: Service
metadata: {name: app, namespace: demo}
spec:
  selector: {app.kubernetes.io/name: app}
  ports: [{port: 80, targetPort: http}]
";

    #[test]
    fn matching_manifests_pass() {
        assert_eq!(check(&docs(APP)), Vec::<String>::new());
    }

    #[test]
    fn a_policy_for_the_old_port_fails() {
        let moved = APP.replace("port: 8080}]}]\n---\nkind: Service", "port: 80}]}]\n---\nkind: Service");
        let problems = check(&docs(&moved));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("NetworkPolicy app allows port"));
    }

    #[test]
    fn a_changed_listen_port_probe_name_and_service_target_fail() {
        let changed = APP.replace("':8080'", "':9090'").replace("port: http}}", "port: web}}").replace("targetPort: http", "targetPort: 7000");
        let problems = check(&docs(&changed));
        assert!(problems.iter().any(|p| p.contains("APP_LISTEN_HTTP=9090")), "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("port name `web`")));
        assert!(problems.iter().any(|p| p.contains("Service app targets port")));
    }

    #[test]
    fn pods_defined_elsewhere_are_not_checked() {
        let policy = "kind: NetworkPolicy\nmetadata: {name: x, namespace: other}\nspec:\n  podSelector: {matchLabels: {a: b}}\n  ingress: [{ports: [{port: 1234}]}]";
        assert!(check(&docs(policy)).is_empty());
    }

    #[test]
    fn cilium_policies_are_checked_and_bad_yaml_is_reported() {
        let cilium = APP.replace("kind: NetworkPolicy", "kind: CiliumNetworkPolicy").replace(
            "podSelector: {matchLabels: {app.kubernetes.io/name: app}}\n  ingress: [{ports: [{protocol: TCP, port: 8080}]}]",
            "endpointSelector: {matchLabels: {k8s:app.kubernetes.io/name: app}}\n  ingress: [{toPorts: [{ports: [{port: '9999'}]}]}]",
        );
        assert!(check(&docs(&cilium)).iter().any(|p| p.contains("CiliumNetworkPolicy app allows port")));
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("flux")).unwrap();
        std::fs::write(dir.path().join("flux/bad.yaml"), "a: [unclosed").unwrap();
        assert!(load(dir.path()).unwrap().1[0].contains("not valid YAML"));
    }

    #[test]
    fn vmrule_shape_is_checked() {
        let rule = r#"kind: VMRule
metadata: {name: test, namespace: demo}
spec:
  groups:
    - name: test
      rules:
        - alert: Test
          expr: up == 0
          labels: {severity: warning}
          annotations: {summary: test}
"#;
        assert_eq!(check(&docs(rule)), Vec::<String>::new());

        let incomplete = rule
            .replace("          expr: up == 0\n", "")
            .replace("          labels: {severity: warning}\n", "")
            .replace("          annotations: {summary: test}\n", "");
        let problems = check(&docs(&incomplete));
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("has no expr")));
        assert!(problems.iter().any(|p| p.contains("has no severity")));
        assert!(problems.iter().any(|p| p.contains("has no summary")));

        let recording = rule
            .replace("alert: Test", "record: test:up")
            .replace("          labels: {severity: warning}\n", "")
            .replace("          annotations: {summary: test}\n", "");
        assert_eq!(check(&docs(&recording)), Vec::<String>::new());
    }
}
