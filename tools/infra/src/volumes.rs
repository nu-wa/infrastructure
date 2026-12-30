//! Work on the cluster's volumes, through kubectl: `infra volume-shrink`, `infra metrics-restore`
//! and `infra mailu-retire`.
//!
//! Longhorn cannot shrink a volume. `volume-shrink` stops Flux and the app, copies the files onto a
//! new, smaller volume, and gives that one the old claim's name. The old volume is kept until the
//! app runs again.

use std::io::Write;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

const LONGHORN: &str = "longhorn-system";
const COPY_IMAGE: &str = "alpine:3.22";
/// On a Flux object this tool suspended, so that a second run after a failure resumes it too.
const SUSPENDED: &str = "infra/suspended-by-volume-tool";
const REPLICAS: &str = "infra/replicas-before-shrink";
const MAILU: [&str; 7] =
    ["mailu-admin", "mailu-clamav", "mailu-dovecot", "mailu-postfix", "mailu-redis", "mailu-rspamd", "mailu-webmail"];

fn kubectl(args: &[&str]) -> Result<String> {
    let out = Command::new("kubectl").args(args).output().context("start kubectl")?;
    if !out.status.success() {
        bail!("kubectl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn get(args: &[&str]) -> Result<Value> {
    let mut all = vec!["get"];
    all.extend(args);
    all.extend(["-o", "json"]);
    Ok(serde_json::from_str(&kubectl(&all)?)?)
}

fn items(list: &Value) -> impl Iterator<Item = &Value> {
    list["items"].as_array().into_iter().flatten()
}

fn text<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap_or_default()
}

fn create(manifest: &Value) -> Result<()> {
    let mut child = Command::new("kubectl").args(["create", "--field-manager=infra", "-f", "-"]).stdin(Stdio::piped()).spawn().context("start kubectl")?;
    child.stdin.take().context("no stdin")?.write_all(manifest.to_string().as_bytes())?;
    if !child.wait()?.success() {
        bail!("kubectl create failed");
    }
    Ok(())
}

fn patch(namespace: &str, resource: &str, patch: &Value) -> Result<()> {
    kubectl(&["-n", namespace, "patch", resource, "--type", "merge", "-p", &patch.to_string()]).map(drop)
}

fn until(what: &str, seconds: u64, mut done: impl FnMut() -> Result<bool>) -> Result<()> {
    let started = Instant::now();
    while !done()? {
        if started.elapsed() > Duration::from_secs(seconds) {
            bail!("gave up waiting for {what}");
        }
        sleep(Duration::from_secs(3));
    }
    Ok(())
}

/// Runs a Job to its end, and removes it when it succeeded.
fn job(namespace: &str, name: &str, pod: Value) -> Result<()> {
    kubectl(&["-n", namespace, "delete", "job", name, "--ignore-not-found", "--wait=true"])?;
    create(&json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": name, "namespace": namespace},
                   "spec": {"backoffLimit": 0, "template": {"spec": pod}}}))?;
    until(&format!("job {namespace}/{name}"), 3600, || {
        let status = get(&["-n", namespace, "job", name])?;
        if status["status"]["failed"].as_u64().unwrap_or(0) > 0 {
            bail!("job {namespace}/{name} failed: kubectl -n {namespace} logs job/{name}");
        }
        Ok(status["status"]["succeeded"].as_u64() == Some(1))
    })?;
    kubectl(&["-n", namespace, "delete", "job", name, "--wait=true"]).map(drop)
}

/// A Kubernetes size in MiB. Only the units these claims use.
fn mib(size: &str) -> Result<u64> {
    let (number, factor) = [("Mi", 1), ("Gi", 1024), ("Ti", 1024 * 1024)]
        .iter()
        .find_map(|(unit, factor)| size.strip_suffix(unit).map(|n| (n, *factor)))
        .with_context(|| format!("{size} is not a size like 64Mi or 8Gi"))?;
    Ok(number.parse::<u64>().with_context(|| format!("{size} is not a size"))? * factor)
}

#[derive(Debug, PartialEq)]
pub struct Target {
    pub namespace: String,
    pub claim: String,
    pub size: String,
    /// Start the new volume empty.
    pub empty: bool,
}

/// `namespace/claim=8Gi`, or `namespace/claim=2Gi,empty`.
pub fn target(arg: &str) -> Result<Target> {
    let usage = || format!("{arg}: expected namespace/claim=size or namespace/claim=size,empty");
    let (claim, size) = arg.split_once('=').with_context(usage)?;
    let (namespace, claim) = claim.split_once('/').with_context(usage)?;
    let (size, empty) = match size.strip_suffix(",empty") {
        Some(size) => (size, true),
        None => (size, false),
    };
    mib(size)?;
    Ok(Target { namespace: namespace.into(), claim: claim.into(), size: size.into(), empty })
}

/// Running, or suspended by an earlier run of this tool. Suspended by hand stays suspended.
fn ours(item: &Value) -> bool {
    item["spec"]["suspend"] != json!(true) || item["metadata"]["annotations"][SUSPENDED] == json!("true")
}

/// The Flux Kustomizations and HelmReleases to suspend and resume, the root first.
fn flux_objects() -> Result<Vec<(String, String)>> {
    let mut found = Vec::new();
    for kind in ["kustomizations.kustomize.toolkit.fluxcd.io", "helmreleases.helm.toolkit.fluxcd.io"] {
        for item in items(&get(&[kind, "-A"])?) {
            if ours(item) {
                found.push((text(item, "/metadata/namespace").to_string(), format!("{kind}/{}", text(item, "/metadata/name"))));
            }
        }
    }
    found.sort_by_key(|(_, resource)| !resource.ends_with("/flux-system"));
    Ok(found)
}

fn suspend(objects: &[(String, String)], value: bool) -> Result<()> {
    let note = if value { json!("true") } else { Value::Null };
    let change = json!({"metadata": {"annotations": {SUSPENDED: note}}, "spec": {"suspend": value}});
    objects.iter().try_for_each(|(ns, resource)| patch(ns, resource, &change))
}

/// The Deployments and StatefulSets whose pods mount the claim.
fn workloads(namespace: &str, claim: &str) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for kind in ["deployment", "statefulset"] {
        for item in items(&get(&["-n", namespace, kind])?) {
            let spec = &item["spec"];
            let mounts = spec["template"]["spec"]["volumes"].as_array().into_iter().flatten()
                .any(|v| v["persistentVolumeClaim"]["claimName"] == claim);
            let templated = spec["volumeClaimTemplates"].as_array().into_iter().flatten()
                .any(|t| claim.starts_with(&format!("{}-{}-", text(t, "/metadata/name"), text(item, "/metadata/name"))));
            if mounts || templated {
                found.push(format!("{kind}/{}", text(item, "/metadata/name")));
            }
        }
    }
    Ok(found)
}

fn scale_down(namespace: &str, workload: &str) -> Result<()> {
    let now = get(&["-n", namespace, workload])?;
    let replicas = now["spec"]["replicas"].as_u64().unwrap_or(1);
    if replicas > 0 {
        kubectl(&["-n", namespace, "annotate", "--overwrite", workload, &format!("{REPLICAS}={replicas}")])?;
    }
    kubectl(&["-n", namespace, "scale", workload, "--replicas=0"]).map(drop)
}

/// Give every workload this tool stopped its replicas back.
fn scale_up() -> Result<Vec<(String, String)>> {
    let mut started = Vec::new();
    for kind in ["deployment", "statefulset"] {
        for item in items(&get(&[kind, "-A"])?) {
            if let Some(replicas) = item["metadata"]["annotations"][REPLICAS].as_str() {
                let ns = text(item, "/metadata/namespace").to_string();
                let workload = format!("{kind}/{}", text(item, "/metadata/name"));
                kubectl(&["-n", &ns, "scale", &workload, &format!("--replicas={replicas}")])?;
                kubectl(&["-n", &ns, "annotate", &workload, &format!("{REPLICAS}-")])?;
                started.push((ns, workload));
            }
        }
    }
    Ok(started)
}

fn pods_using(namespace: &str, claim: &str) -> Result<usize> {
    Ok(items(&get(&["-n", namespace, "pods"])?)
        .filter(|pod| !matches!(text(pod, "/status/phase"), "Succeeded" | "Failed"))
        .filter(|pod| pod["spec"]["volumes"].as_array().into_iter().flatten().any(|v| v["persistentVolumeClaim"]["claimName"] == claim))
        .count())
}

/// Stop what mounts the claim, and the operator that would start it again.
fn stop(namespace: &str, claim: &str) -> Result<()> {
    for cron in items(&get(&["-n", namespace, "cronjob"])?) {
        patch(namespace, &format!("cronjob/{}", text(cron, "/metadata/name")), &json!({"spec": {"suspend": true}}))?;
    }
    let found = workloads(namespace, claim)?;
    if namespace == "victoria-metrics" {
        for operator in items(&get(&["-n", namespace, "deployment", "-l", "app.kubernetes.io/name=victoria-metrics-operator"])?) {
            scale_down(namespace, &format!("deployment/{}", text(operator, "/metadata/name")))?;
        }
    }
    for workload in &found {
        scale_down(namespace, workload)?;
    }
    until(&format!("the pods using {namespace}/{claim} to stop"), 600, || Ok(pods_using(namespace, claim)? == 0))
}

fn resume_cronjobs(targets: &[Target]) -> Result<()> {
    for target in targets {
        for cron in items(&get(&["-n", &target.namespace, "cronjob"])?) {
            let resource = format!("cronjob/{}", text(cron, "/metadata/name"));
            patch(&target.namespace, &resource, &json!({"spec": {"suspend": false}}))?;
        }
    }
    Ok(())
}

fn claim_manifest(old: &Value, name: &str, size: &str, volume: Option<&str>) -> Value {
    let mut metadata = json!({"name": name, "namespace": old["metadata"]["namespace"]});
    let mut spec = json!({"accessModes": old["spec"]["accessModes"], "storageClassName": old["spec"]["storageClassName"],
                          "resources": {"requests": {"storage": size}}});
    if let Some(volume) = volume {
        // The labels and Helm's or Flux's ownership notes, so they keep treating the claim as theirs.
        metadata["labels"] = old["metadata"]["labels"].clone();
        let mut annotations = old["metadata"]["annotations"].as_object().cloned().unwrap_or_default();
        annotations.retain(|key, _| !key.starts_with("pv.kubernetes.io/") && !key.contains("storage-provisioner")
            && key != "volume.kubernetes.io/selected-node");
        metadata["annotations"] = Value::Object(annotations);
        spec["volumeName"] = json!(volume);
    }
    json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": metadata, "spec": spec})
}

fn copy_pod(from: &str, to: &str) -> Value {
    json!({
        "restartPolicy": "Never", "automountServiceAccountToken": false,
        "containers": [{
            "name": "copy", "image": COPY_IMAGE,
            "command": ["sh", "-c", "cp -a /from/. /to/ && diff -rq /from /to"],
            "volumeMounts": [{"name": "from", "mountPath": "/from", "readOnly": true}, {"name": "to", "mountPath": "/to"}],
        }],
        "volumes": [{"name": "from", "persistentVolumeClaim": {"claimName": from}},
                    {"name": "to", "persistentVolumeClaim": {"claimName": to}}],
    })
}

fn retain(volume: &str) -> Result<()> {
    kubectl(&["patch", "pv", volume, "--type", "merge", "-p", r#"{"spec":{"persistentVolumeReclaimPolicy":"Retain"}}"#]).map(drop)
}

fn remove_claim(namespace: &str, claim: &str) -> Result<()> {
    kubectl(&["-n", namespace, "delete", "pvc", claim, "--ignore-not-found", "--wait=true", "--timeout=300s"]).map(drop)
}

/// Flux takes what a `kubectl…` manager wrote as its own, then drops whatever its manifest does not
/// name. For the new claim's binding to its volume that fails the whole apply: it cannot be removed.
/// So the binding gets an owner Flux leaves alone.
fn renamed(fields: &Value) -> Option<Value> {
    let mut fields = fields.as_array()?.clone();
    let mut changed = false;
    for entry in &mut fields {
        let manager = text(entry, "/manager");
        let takes = manager.starts_with("kubectl") || manager == "kustomize-controller";
        if takes && entry.pointer("/fieldsV1/f:spec/f:volumeName").is_some() {
            entry["manager"] = json!("infra");
            entry["operation"] = json!("Update");
            changed = true;
        }
    }
    changed.then_some(Value::Array(fields))
}

fn keep_from_flux(namespace: &str, claim: &str) -> Result<()> {
    let pvc = get(&["-n", namespace, "pvc", claim, "--show-managed-fields"])?;
    let Some(fields) = renamed(&pvc["metadata"]["managedFields"]) else { return Ok(()) };
    let change = json!([{"op": "replace", "path": "/metadata/managedFields", "value": fields}]);
    kubectl(&["-n", namespace, "patch", "pvc", claim, "--type", "json", "-p", &change.to_string()]).map(drop)
}

/// The volumes these claims had before: kept, unbound, and still pointing at their claim.
fn left_over(targets: &[Target]) -> Result<Vec<(usize, String)>> {
    let volumes = get(&["pv"])?;
    Ok(items(&volumes)
        .filter(|pv| text(pv, "/status/phase") == "Released")
        .filter_map(|pv| {
            let index = targets.iter().position(|t| {
                t.namespace == text(pv, "/spec/claimRef/namespace") && t.claim == text(pv, "/spec/claimRef/name")
            })?;
            Some((index, text(pv, "/metadata/name").to_string()))
        })
        .collect())
}

/// The operator makes the claim as big as its VMSingle says, and it starts again before Flux has
/// handed it the new size.
fn resize_vmsingle(namespace: &str, claim: &str, size: &str) -> Result<()> {
    let Some(name) = claim.strip_prefix("vmsingle-") else { return Ok(()) };
    patch(namespace, &format!("vmsingle.operator.victoriametrics.com/{name}"),
          &json!({"spec": {"storage": {"resources": {"requests": {"storage": size}}}}}))
}

/// Replaces one claim's volume. Returns the old volume, which is still there.
fn shrink_one(t: &Target) -> Result<()> {
    let (ns, claim) = (t.namespace.as_str(), t.claim.as_str());
    let old = get(&["-n", ns, "pvc", claim])?;
    let size = text(&old, "/spec/resources/requests/storage");
    if mib(size)? <= mib(&t.size)? {
        println!("{ns}/{claim}: already {size}");
        return Ok(());
    }
    let old_volume = text(&old, "/spec/volumeName").to_string();
    let temporary = format!("{claim}-shrink");
    println!("{ns}/{claim}: {size} -> {}", t.size);
    stop(ns, claim)?;

    remove_claim(ns, &temporary)?;
    create(&claim_manifest(&old, &temporary, &t.size, None))?;
    if t.empty {
        // Bound volumes only: let the provisioner make it before it changes hands.
        until(&temporary, 300, || Ok(text(&get(&["-n", ns, "pvc", &temporary])?, "/status/phase") == "Bound"))?;
    } else {
        job(ns, "volume-shrink", copy_pod(claim, &temporary))?;
    }
    let new_volume = text(&get(&["-n", ns, "pvc", &temporary])?, "/spec/volumeName").to_string();
    if new_volume.is_empty() {
        bail!("{ns}/{temporary} got no volume");
    }

    retain(&old_volume)?;
    retain(&new_volume)?;
    remove_claim(ns, &temporary)?;
    // A StatefulSet refuses a new size in its template; Helm makes it again.
    for workload in workloads(ns, claim)?.iter().filter(|w| w.starts_with("statefulset/")) {
        if get(&["-n", ns, workload])?["spec"]["volumeClaimTemplates"].is_array() {
            kubectl(&["-n", ns, "delete", workload, "--cascade=orphan"])?;
        }
    }
    remove_claim(ns, claim)?;
    kubectl(&["patch", "pv", &new_volume, "--type", "json", "-p", r#"[{"op":"remove","path":"/spec/claimRef"}]"#])?;
    create(&claim_manifest(&old, claim, &t.size, Some(&new_volume)))?;
    until(&format!("{ns}/{claim} to bind"), 300, || Ok(text(&get(&["-n", ns, "pvc", claim])?, "/status/phase") == "Bound"))?;
    kubectl(&["patch", "pv", &new_volume, "--type", "merge", "-p", r#"{"spec":{"persistentVolumeReclaimPolicy":"Delete"}}"#])?;
    resize_vmsingle(ns, claim, &t.size)
}

fn delete_volume(volume: &str) -> Result<()> {
    kubectl(&["delete", "pv", volume, "--ignore-not-found"])?;
    kubectl(&["-n", LONGHORN, "delete", "volumes.longhorn.io", volume, "--ignore-not-found"]).map(drop)
}

pub fn shrink(args: &[String]) -> Result<()> {
    let targets = args.iter().map(|a| target(a)).collect::<Result<Vec<_>>>()?;
    for t in &targets {
        get(&["-n", &t.namespace, "pvc", &t.claim])?;
    }
    let flux = flux_objects()?;
    suspend(&flux, true)?;
    targets
        .iter()
        .try_for_each(|t| {
            shrink_one(t)?;
            keep_from_flux(&t.namespace, &t.claim)
        })
        .context("Flux stays suspended and the apps stopped; old volumes are kept. Fix the cause and run this again")?;
    scale_up()?;
    resume_cronjobs(&targets)?;
    suspend(&flux, false)?;

    // An old volume goes only once what mounts its claim runs again.
    let mut deleted = 0;
    for (index, volume) in left_over(&targets)? {
        let (ns, claim) = (&targets[index].namespace, &targets[index].claim);
        // Helm may still be making a StatefulSet again.
        let found = until(&format!("an app using {ns}/{claim}"), 600, || Ok(!workloads(ns, claim)?.is_empty()))
            .and_then(|()| workloads(ns, claim));
        let ready = found.and_then(|all| {
            all.iter().try_for_each(|w| kubectl(&["-n", ns, "rollout", "status", w, "--timeout=600s"]).map(drop))
        });
        match ready {
            Ok(()) => {
                delete_volume(&volume)?;
                deleted += 1;
            }
            Err(error) => println!("{ns}/{claim}: old volume {volume} kept: {error:#}"),
        }
    }
    println!("done; {deleted} old volumes deleted");
    Ok(())
}

/// Put the metrics of one backup back: `latest`, `weekly/<date>` or `full/<date>`.
pub fn restore_metrics(from: &str) -> Result<()> {
    let ns = "victoria-metrics";
    let claim = "vmsingle-victoria-metrics-k8s-stack";
    let cron = get(&["-n", ns, "cronjob", "metrics-backup"])?;
    let pod = &cron["spec"]["jobTemplate"]["spec"]["template"]["spec"];
    let image = text(pod, "/initContainers/0/image").replace("/vmbackup:", "/vmrestore:");
    let flux = flux_objects()?;
    suspend(&flux, true)?;
    stop(ns, claim)?;
    job(ns, "metrics-restore", json!({
        "restartPolicy": "Never", "automountServiceAccountToken": false,
        "containers": [{
            "name": "restore", "image": image,
            "command": ["/bin/sh", "-c",
                "/vmrestore-prod -customS3Endpoint=\"$S3_ENDPOINT\" -s3ForcePathStyle=true -src=\"s3://vm-backups/$FROM\" -storageDataPath=/data"],
            "env": [{"name": "FROM", "value": from}, {"name": "AWS_REGION", "value": "garage"}],
            "envFrom": [{"secretRef": {"name": "vm-backup"}}],
            "volumeMounts": [{"name": "data", "mountPath": "/data"}],
        }],
        "volumes": [{"name": "data", "persistentVolumeClaim": {"claimName": claim}}],
    }))
    .context("Flux stays suspended and VictoriaMetrics stopped")?;
    scale_up()?;
    resume_cronjobs(&[Target { namespace: ns.into(), claim: claim.into(), size: "1Gi".into(), empty: false }])?;
    suspend(&flux, false)?;
    println!("restored {from}");
    Ok(())
}

fn snapshot_and_backup(volume: &str, name: &str) -> [Value; 2] {
    [
        json!({"apiVersion": "longhorn.io/v1beta2", "kind": "Snapshot", "metadata": {"name": name, "namespace": LONGHORN},
               "spec": {"volume": volume, "createSnapshot": true}}),
        json!({"apiVersion": "longhorn.io/v1beta2", "kind": "Backup",
               "metadata": {"name": name, "namespace": LONGHORN, "labels": {"backup-volume": volume, "backup-target": "default"}},
               "spec": {"snapshotName": name}}),
    ]
}

/// Back the old Mailu volumes up as they are now, and only when all seven are there, delete them.
pub fn retire_mailu() -> Result<()> {
    for volume in MAILU {
        let pv = get(&["pv", volume])?;
        if text(&pv, "/status/phase") != "Released" {
            bail!("{volume} is not Released: something still uses it, nothing was deleted");
        }
    }
    let run = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    for volume in MAILU {
        let name = format!("{volume}-final-{run}");
        let [snapshot, backup] = snapshot_and_backup(volume, &name);
        println!("{volume}: backing up");
        create(&snapshot)?;
        until(&format!("the snapshot of {volume}"), 900, || {
            Ok(get(&["-n", LONGHORN, "snapshots.longhorn.io", &name])?["status"]["readyToUse"] == json!(true))
        })?;
        create(&backup)?;
        until(&format!("the backup of {volume}"), 3600, || {
            let state = get(&["-n", LONGHORN, "backups.longhorn.io", &name])?;
            match text(&state, "/status/state") {
                "Error" => bail!("the backup of {volume} failed, nothing was deleted: {}", text(&state, "/status/error")),
                state => Ok(state == "Completed"),
            }
        })?;
    }
    for volume in MAILU {
        delete_volume(volume)?;
        println!("{volume}: deleted; its backup is {volume}-final-{run}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_run_resumes_what_the_first_suspended() {
        assert!(ours(&json!({"spec": {}})));
        assert!(ours(&json!({"spec": {"suspend": true}, "metadata": {"annotations": {SUSPENDED: "true"}}})));
        assert!(!ours(&json!({"spec": {"suspend": true}, "metadata": {}})));
    }

    #[test]
    fn the_volume_binding_is_taken_from_flux() {
        let binding = json!({"f:spec": {"f:volumeName": {}}});
        let fields = json!([{"manager": "kustomize-controller", "operation": "Apply", "fieldsV1": binding},
                            {"manager": "kube-controller-manager", "operation": "Update", "fieldsV1": binding}]);
        let new = renamed(&fields).unwrap();
        assert_eq!((new[0]["manager"].as_str(), new[0]["operation"].as_str()), (Some("infra"), Some("Update")));
        assert_eq!(new[1]["manager"], "kube-controller-manager");
        // What Flux owns without the binding stays its own.
        assert!(renamed(&json!([{"manager": "kustomize-controller", "fieldsV1": {"f:spec": {}}}])).is_none());
    }

    #[test]
    fn targets_are_parsed() {
        let t = target("tools/tools-valkey=2Gi,empty").unwrap();
        assert_eq!((t.namespace.as_str(), t.claim.as_str(), t.size.as_str(), t.empty), ("tools", "tools-valkey", "2Gi", true));
        assert!(!target("ntfy/ntfy=64Mi").unwrap().empty);
        assert!(target("ntfy=64Mi").is_err());
        assert!(target("ntfy/ntfy=64MB").is_err());
        assert!(mib("64Gi").unwrap() > mib("64Mi").unwrap());
    }

    #[test]
    fn the_new_claim_keeps_its_owner_and_drops_binding_notes() {
        let old = json!({"metadata": {"namespace": "a", "labels": {"app": "x"},
            "annotations": {"meta.helm.sh/release-name": "x", "pv.kubernetes.io/bind-completed": "yes"}},
            "spec": {"accessModes": ["ReadWriteOnce"], "storageClassName": "longhorn"}});
        let new = claim_manifest(&old, "c", "1Gi", Some("pv-new"));
        assert_eq!(new["metadata"]["annotations"], json!({"meta.helm.sh/release-name": "x"}));
        assert_eq!(new["spec"]["volumeName"], "pv-new");
        assert!(claim_manifest(&old, "t", "1Gi", None)["metadata"]["labels"].is_null());
    }
}
