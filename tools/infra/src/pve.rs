//! PVE REST client plus the effective-ACL preflight check. Error messages deliberately never contain the
//! request payload or response body: guest stdin can contain the recovery hash.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;

/// TLS verification policy for the PVE endpoint.
pub enum TlsPolicy {
    /// Verify the server certificate against the webpki root store.
    Verify,
    /// Trust only this certificate authority: the host's own, fetched when it was set up.
    Authority(std::path::PathBuf),
    /// Accept any certificate. Only for lab endpoints whose host matches the
    /// explicitly allowed host; this replaces the old PROXMOX_VE_INSECURE
    /// env-var bypass.
    LabSelfSigned,
}

impl TlsPolicy {
    /// Production: the host's own authority if it is known, else public certificates.
    pub fn production() -> TlsPolicy {
        let authority = crate::host::authority();
        if authority.is_file() { TlsPolicy::Authority(authority) } else { TlsPolicy::Verify }
    }

    /// Allow self-signed TLS only when the endpoint URL's host equals
    /// `allowed_host`.
    pub fn lab(endpoint: &str, allowed_host: &str) -> Result<TlsPolicy> {
        let without_scheme = endpoint.split("://").nth(1).unwrap_or(endpoint);
        let authority = without_scheme.split('/').next().unwrap_or("");
        let host = authority
            .rsplit('@')
            .next()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("");
        if host == allowed_host {
            Ok(TlsPolicy::LabSelfSigned)
        } else {
            Err(anyhow!(
                "Refusing self-signed TLS: endpoint host '{host}' is not the allowed lab host '{allowed_host}'"
            ))
        }
    }
}

/// RFC 3986 percent-encoding: unreserved characters pass through, everything
/// else becomes an uppercase `%XX` byte escape.
pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Build the sanitized HTTP-error message. Never includes the payload, body,
/// or token — only the status code and the resource path.
pub fn http_error(status: u16, resource: &str) -> anyhow::Error {
    anyhow!("PVE HTTP {status} on {resource}; request failed")
}

/// JSON truthiness (null/0/false/""/[]/{} are falsy).
pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// The crypto backend for TLS to Proxmox. rustls 0.23.48 deprecated the ring provider because
/// it lacks post-quantum key exchange. ureq 2 only ships ring, and the lab and Proxmox talk
/// over a private network, so this stays on ring, in this one place, until ureq is upgraded.
#[allow(deprecated)]
fn crypto_provider() -> ureq::rustls::crypto::CryptoProvider {
    ureq::rustls::crypto::ring::default_provider()
}

/// A `ServerCertVerifier` that accepts any certificate. Lab use only.
#[derive(Debug)]
struct AnyCertVerifier;

impl ureq::rustls::client::danger::ServerCertVerifier for AnyCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &ureq::rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[ureq::rustls::pki_types::CertificateDer<'_>],
        _server_name: &ureq::rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: ureq::rustls::pki_types::UnixTime,
    ) -> std::result::Result<
        ureq::rustls::client::danger::ServerCertVerified,
        ureq::rustls::Error,
    > {
        Ok(ureq::rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &ureq::rustls::pki_types::CertificateDer<'_>,
        dss: &ureq::rustls::DigitallySignedStruct,
    ) -> std::result::Result<ureq::rustls::client::danger::HandshakeSignatureValid, ureq::rustls::Error>
    {
        ureq::rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &crypto_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &ureq::rustls::pki_types::CertificateDer<'_>,
        dss: &ureq::rustls::DigitallySignedStruct,
    ) -> std::result::Result<ureq::rustls::client::danger::HandshakeSignatureValid, ureq::rustls::Error>
    {
        ureq::rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &crypto_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<ureq::rustls::SignatureScheme> {
        crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Minimal PVE REST client. The token is held in a zeroizing `SecretString`
/// so it is wiped on drop and never rendered by `Debug`.
pub struct Api {
    endpoint: String,
    token: crate::password::SecretString,
    agent: ureq::Agent,
}

impl Api {
    /// Build a client for `endpoint` (e.g. `https://pve-lab:8006`). The base
    /// URL is normalized to `<endpoint>/api2/json`.
    pub fn new(endpoint: &str, token: &str, policy: TlsPolicy) -> Result<Api> {
        let endpoint = format!("{}/api2/json", endpoint.trim_end_matches('/'));
        let agent = match policy {
            TlsPolicy::Verify => ureq::AgentBuilder::new().build(),
            TlsPolicy::Authority(file) => {
                let pem = std::fs::read(&file).with_context(|| format!("read {}", file.display()))?;
                let mut roots = ureq::rustls::RootCertStore::empty();
                for certificate in rustls_pemfile::certs(&mut pem.as_slice()) {
                    roots.add(certificate?)?;
                }
                let tls_config = ureq::rustls::ClientConfig::builder_with_provider(Arc::new(crypto_provider()))
                    .with_safe_default_protocol_versions()?.with_root_certificates(roots).with_no_client_auth();
                ureq::AgentBuilder::new().tls_config(Arc::new(tls_config)).build()
            }
            TlsPolicy::LabSelfSigned => {
                let tls_config = ureq::rustls::ClientConfig::builder_with_provider(Arc::new(crypto_provider()))
                    .with_safe_default_protocol_versions()?
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(AnyCertVerifier))
                    .with_no_client_auth();
                ureq::AgentBuilder::new()
                    .tls_config(Arc::new(tls_config))
                    .build()
            }
        };
        Ok(Api {
            endpoint,
            token: crate::password::SecretString::from(token),
            agent,
        })
    }

    fn request(
        &self,
        method: &str,
        resource: &str,
        query: &[(String, String)],
        payload: Option<&Value>,
    ) -> Result<Value> {
        let mut url = format!("{}{}", self.endpoint, resource);
        if !query.is_empty() {
            let pairs: Vec<String> = query
                .iter()
                .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
                .collect();
            url.push('?');
            url.push_str(&pairs.join("&"));
        }
        let request = self
            .agent
            .request(method, &url)
            .set("Authorization", &format!("PVEAPIToken={}", self.token.expose_secret()));
        let response = match payload {
            Some(body) => request.send_json(body.clone()),
            None => request.call(),
        };
        let response = match response {
            Ok(r) => r,
            // Never include the request payload or response body: guest stdin
            // can contain the recovery hash.
            Err(ureq::Error::Status(status, _)) => return Err(http_error(status, resource)),
            Err(ureq::Error::Transport(_)) => {
                return Err(anyhow!(
                    "Could not reach PVE; check the endpoint, WireGuard, and TLS trust"
                ))
            }
        };
        let body: Value = response
            .into_json()
            .map_err(|_| anyhow!("Invalid JSON response from PVE on {resource}"))?;
        if !body.is_object() || body.get("data").is_none_or(Value::is_null) {
            bail!("PVE returned no data on {resource}");
        }
        Ok(body["data"].clone())
    }
}

/// The subset of the PVE API used by the preflight check, so tests can mock it.
pub trait Pve {
    /// GET `<endpoint><resource>?<urlencoded query>`; returns the `data` member.
    fn get(&self, resource: &str, query: &[(String, String)]) -> Result<Value>;
    /// POST a JSON payload to `resource`; returns the `data` member.
    fn post(&self, resource: &str, payload: &Value) -> Result<Value>;
}

impl Pve for Api {
    fn get(&self, resource: &str, query: &[(String, String)]) -> Result<Value> {
        self.request("GET", resource, query, None)
    }

    fn post(&self, resource: &str, payload: &Value) -> Result<Value> {
        self.request("POST", resource, &[], Some(payload))
    }
}

impl crate::password::Agent for Api {
    fn get(&self, resource: &str, query: &[(String, String)]) -> Result<Value> {
        Pve::get(self, resource, query)
    }

    fn post(&self, resource: &str, payload: &Value) -> Result<Value> {
        Pve::post(self, resource, payload)
    }
}

/// Check the token's effective ACLs for this repository's PVE resources:
/// every required privilege must be present on each exact path (a
/// non-propagating 0 grant still counts), and every required storage must be
/// active, enabled, and expose the required content types. Returns the
/// requirements that were verified.
pub fn check(api: &dyn Pve, config: &Value, plan: Option<&Value>) -> Result<crate::plan::Requirements> {
    let reqs = crate::plan::requirements(config, plan)?;

    let mut missing: Vec<String> = Vec::new();
    for (path, required) in &reqs.paths {
        let response = api.get("/access/permissions", &[("path".to_string(), path.clone())])?;
        let effective = response
            .get(path)
            .and_then(Value::as_object)
            .with_context(|| format!("Invalid effective permission response for {path}"))?;
        // The values are propagation flags: 0 still means the privilege exists.
        for privilege in required {
            let granted = match effective.get(privilege) {
                Some(Value::Number(n)) => n.as_i64().is_some_and(|v| v == 0 || v == 1),
                Some(Value::Bool(true)) => true,
                _ => false,
            };
            if !granted {
                missing.push(format!("  {path}: {privilege}"));
            }
        }
    }
    if !missing.is_empty() {
        bail!(
            "Missing effective PVE privileges (user/token intersection):\n{}",
            missing.join("\n")
        );
    }

    let node = urlencode(
        config["proxmox"]["node_name"]
            .as_str()
            .context("config.proxmox.node_name is missing")?,
    );
    for (storage, required) in &reqs.storages {
        let prefix = format!("/nodes/{node}/storage/{}", urlencode(storage));
        let status = api.get(&format!("{prefix}/status"), &[])?;
        let status = status
            .as_object()
            .with_context(|| format!("Invalid storage status for {storage}"))?;
        if !truthy(status.get("active")) || !truthy(status.get("enabled")) {
            bail!("PVE storage {storage} is not active and enabled on this node");
        }
        let content = status.get("content").and_then(Value::as_str).unwrap_or("");
        let available: BTreeSet<&str> = content.split(',').collect();
        let missing_content: Vec<&str> = required
            .iter()
            .map(String::as_str)
            .filter(|c| !available.contains(c))
            .collect();
        if !missing_content.is_empty() {
            let mut sorted = missing_content.clone();
            sorted.sort_unstable();
            bail!("PVE storage {storage} lacks content types: {}", sorted.join(", "));
        }
        let uploadable: BTreeSet<String> = ["import".to_string(), "iso".to_string()].into();
        for content_type in required.intersection(&uploadable) {
            let listing = api.get(
                &format!("{prefix}/content"),
                &[("content".to_string(), content_type.clone())],
            )?;
            if !listing.is_array() {
                bail!("PVE returned an invalid {content_type} listing for {storage}");
            }
        }
    }
    Ok(reqs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    fn config() -> Value {
        json!({
            "proxmox": {
                "node_name": "pve-lab",
                "image_datastore_id": "local",
                "iso_datastore_id": "local",
                "disk_datastore_id": "local-lvm"
            },
            "provision": {
                "nixos": {"router": {}, "workstation": {}},
                "talos": []
            },
            "vms": {"router": {"vm_id": 100}, "workstation": {"vm_id": 200}},
            "networks": {
                "wan": {"bridge": "vmbr1", "vlan_id": null},
                "mgmt": {"bridge": "vmbr2", "vlan_id": 1},
                "tech": {"bridge": "vmbr2", "vlan_id": 20}
            },
            "talos": {"nodes": {"talos-01": {"vm_id": 400}}}
        })
    }

    fn create_plan() -> Value {
        json!({"resource_changes": [
            {"address": "module.vms[\"router\"].proxmox_virtual_environment_vm.this",
             "type": "proxmox_virtual_environment_vm", "mode": "managed",
             "change": {"actions": ["create"], "before": null,
               "after": {"node_name": "pve-lab", "vm_id": 100, "protection": true, "started": true,
                 "startup": [{"order": 1}],
                 "disk": [{"datastore_id": "local-lvm", "interface": "scsi0", "size": 32}],
                 "network_device": [
                    {"bridge": "vmbr1", "vlan_id": null},
                    {"bridge": "vmbr2", "vlan_id": 1},
                    {"bridge": "vmbr2", "vlan_id": 20}]}}},
            {"address": "upload", "type": "proxmox_virtual_environment_file", "mode": "managed",
             "change": {"actions": ["create"], "before": null,
               "after": {"node_name": "pve-lab", "datastore_id": "local", "content_type": "import", "overwrite": false}}}
        ]})
    }

    type Response = (String, Vec<(String, String)>);

    struct MockPve {
        permissions: BTreeMap<String, BTreeMap<String, i64>>,
        responses: RefCell<Vec<Response>>,
        status_override: Option<Value>,
    }

    impl MockPve {
        fn new(required: &BTreeMap<String, BTreeSet<String>>) -> MockPve {
            MockPve {
                permissions: required
                    .iter()
                    .map(|(p, privs)| (p.clone(), privs.iter().map(|v| (v.clone(), 1)).collect()))
                    .collect(),
                responses: RefCell::new(Vec::new()),
                status_override: None,
            }
        }
    }

    impl Pve for MockPve {
        fn get(&self, resource: &str, query: &[(String, String)]) -> Result<Value> {
            self.responses
                .borrow_mut()
                .push((resource.to_string(), query.to_vec()));
            if resource == "/access/permissions" {
                let requested = &query[0].1;
                let grants = self
                    .permissions
                    .get(requested)
                    .cloned()
                    .unwrap_or_default();
                Ok(json!({ requested: grants }))
            } else if resource.ends_with("/status") {
                Ok(self.status_override.clone().unwrap_or_else(|| {
                    json!({"active": 1, "enabled": 1, "content": "images,import,iso"})
                }))
            } else if resource.ends_with("/content") {
                Ok(json!([]))
            } else {
                bail!("unexpected resource {resource}")
            }
        }

        fn post(&self, resource: &str, _payload: &Value) -> Result<Value> {
            bail!("unexpected post {resource}")
        }
    }

    #[test]
    fn complete_create_plan_passes_and_queries_exact_paths() {
        let config = config();
        let plan = create_plan();
        let required = crate::plan::requirements(&config, Some(&plan)).unwrap();
        let mock = MockPve::new(&required.paths);
        let reqs = check(&mock, &config, Some(&plan)).unwrap();
        assert!(reqs.paths["/"].contains("Sys.Modify"));
        assert!(reqs.paths["/vms/100"].contains("VM.GuestAgent.Audit"));
        assert!(reqs.paths["/storage/local"].contains("Datastore.AllocateTemplate"));
        let responses = mock.responses.borrow();
        for path in [
            "/nodes/pve-lab",
            "/storage/local",
            "/storage/local-lvm",
            "/vms/100",
            "/vms/200",
            "/sdn/zones/localnetwork/vmbr1",
            "/sdn/zones/localnetwork/vmbr2/1",
            "/sdn/zones/localnetwork/vmbr2/20",
        ] {
            assert!(
                responses.contains(&(
                    "/access/permissions".to_string(),
                    vec![("path".to_string(), path.to_string())]
                )),
                "missing query for {path}"
            );
        }
    }

    #[test]
    fn removing_each_required_privilege_fails_before_any_content_listing() {
        let config = config();
        let plan = create_plan();
        let required = crate::plan::requirements(&config, Some(&plan)).unwrap();
        for (path, privileges) in &required.paths {
            for privilege in privileges {
                let mut mock = MockPve::new(&required.paths);
                mock.permissions.get_mut(path).unwrap().remove(privilege);
                let err = check(&mock, &config, Some(&plan)).unwrap_err();
                assert!(
                    err.to_string().contains(&format!("{path}: {privilege}")),
                    "error missing '{path}: {privilege}': {err}"
                );
                assert!(
                    !mock
                        .responses
                        .borrow()
                        .iter()
                        .any(|(r, _)| r.ends_with("/content")),
                    "a /content listing was queried despite missing privileges"
                );
            }
        }
    }

    #[test]
    fn nonpropagating_grants_still_count_as_permissions() {
        let config = config();
        let plan = create_plan();
        let required = crate::plan::requirements(&config, Some(&plan)).unwrap();
        let mut mock = MockPve::new(&required.paths);
        for grants in mock.permissions.values_mut() {
            for v in grants.values_mut() {
                *v = 0;
            }
        }
        check(&mock, &config, Some(&plan)).unwrap();
    }

    #[test]
    fn disabled_storage_and_missing_import_support_fail() {
        let config = config();
        let plan = create_plan();
        let required = crate::plan::requirements(&config, Some(&plan)).unwrap();

        let mut mock = MockPve::new(&required.paths);
        mock.status_override = Some(json!({"active": 1, "enabled": 1, "content": "images"}));
        let err = check(&mock, &config, Some(&plan)).unwrap_err();
        assert!(
            err.to_string().contains("lacks content types: import"),
            "{err}"
        );

        let mut mock = MockPve::new(&required.paths);
        mock.status_override = Some(json!({"active": 0, "enabled": 1}));
        let err = check(&mock, &config, Some(&plan)).unwrap_err();
        assert!(err.to_string().contains("not active"), "{err}");
    }

    #[test]
    fn http_error_is_redacted() {
        let err = http_error(401, "/x");
        let msg = err.to_string();
        assert!(msg.contains("401"), "{msg}");
        assert!(!msg.contains("private-token"), "{msg}");
        assert!(!msg.contains("recovery-hash-sample"), "{msg}");
        assert!(msg.contains("/x"), "{msg}");
    }

    #[test]
    fn urlencode_encodes_only_unreserved() {
        assert_eq!(urlencode("/vms/100"), "%2Fvms%2F100");
        assert_eq!(urlencode("vmbr2"), "vmbr2");
        assert_eq!(urlencode("a b~._-"), "a%20b~._-");
        assert_eq!(urlencode("pve-lab:8006"), "pve-lab%3A8006");
    }

    #[test]
    fn lab_policy_requires_matching_host() {
        assert!(matches!(
            TlsPolicy::lab("https://pve-lab.example:8006", "pve-lab.example").unwrap(),
            TlsPolicy::LabSelfSigned
        ));
        assert!(TlsPolicy::lab("https://evil.example", "pve-lab.example").is_err());
        assert!(TlsPolicy::lab("https://pve-lab.example.evil.example", "pve-lab.example").is_err());
    }
}
