use super::*;

/// public role gets its own loopback address on the PC and every forwarded port gets an
/// internal port (`LISTEN_OFFSET` + port) that a lab-only Proxmox rule sends on to the router's
/// ingress address. Windows, through mirrored WSL networking, reaches the same loopback addresses.
pub(super) const LISTEN_OFFSET: u32 = 20000;

#[derive(Debug, PartialEq)]
pub(super) struct Ingress {
    pub(super) loopback: &'static str,
    pub(super) protocol: String,
    port: u16,
    internal_port: u16,
    ingress_ip: String,
}

pub(super) fn loopback_for(role: &str) -> Result<&'static str> {
    match role {
        "primary" => Ok("127.0.0.2"),
        "caddy" => Ok("127.0.0.3"),
        "kubernetes" => Ok("127.0.0.4"),
        other => bail!("no lab loopback address for the public role {other}; add one in labvm.rs"),
    }
}

pub(super) fn ingress_plan(rendered: &Value) -> Result<Vec<Ingress>> {
    let router = &rendered["router"];
    let mut plan = Vec::new();
    for forward in router["public_forwards"].as_array().into_iter().flatten() {
        let role = forward["public_ip"].as_str().context("public forward without public_ip")?;
        let port = forward["port"].as_u64().context("public forward without port")? as u32;
        // Keep lab-only listeners in the unprivileged range for high public ports too.
        let internal_port = if port + LISTEN_OFFSET <= 65535 {
            port + LISTEN_OFFSET
        } else {
            port - LISTEN_OFFSET
        };
        let ingress = router["public_ingress_addresses"][role]
            .as_str()
            .with_context(|| format!("no ingress address for the public role {role}"))?;
        plan.push(Ingress {
            loopback: loopback_for(role)?,
            protocol: forward["protocol"].as_str().context("public forward without protocol")?.to_string(),
            port: port as u16,
            internal_port: internal_port as u16,
            ingress_ip: ingress.split('/').next().unwrap_or_default().to_string(),
        });
    }
    Ok(plan)
}

/// passt options for a plan. WSL's mirrored networking only exposes a port to Windows on any
/// 127.x address when the same port is also open on 127.0.0.1, so each port gets that listener too.
pub(super) fn passt_forward_args(plan: &[Ingress]) -> Vec<String> {
    let mut args = Vec::new();
    let mut anchored = Vec::new();
    for rule in plan {
        let flag = if rule.protocol == "udp" { "-u" } else { "-t" };
        args.push(flag.to_string());
        args.push(format!("{}/{}:{}", rule.loopback, rule.port, rule.internal_port));
        if !anchored.contains(&(flag, rule.port)) {
            anchored.push((flag, rule.port));
            args.push(flag.to_string());
            args.push(format!("127.0.0.1/{}:{}", rule.port, rule.internal_port));
        }
    }
    args
}

/// nftables rules for the Proxmox host: the internal port on its public address goes to the
/// router's ingress address and original port, as the production rule for that role would.
pub(super) fn ingress_rules(plan: &[Ingress], public_address: &str, bridge: &str) -> String {
    let mut text = String::from("table ip lab_ingress {\n  chain prerouting {\n    type nat hook prerouting priority dstnat - 10; policy accept;\n");
    for rule in plan {
        text.push_str(&format!(
            "    iifname \"{bridge}\" ip daddr {public_address} {} dport {} dnat to {}:{}\n",
            rule.protocol, rule.internal_port, rule.ingress_ip, rule.port
        ));
    }
    text.push_str("  }\n}\n");
    text
}

#[cfg(test)]
mod ingress_tests {
    use super::*;

    fn rendered() -> Value {
        json!({"router": {
            "public_ingress_addresses": {"primary": "10.54.254.3/29", "caddy": "10.54.254.4/29"},
            "public_forwards": [
                {"public_ip": "caddy", "protocol": "tcp", "port": 443},
                {"public_ip": "caddy", "protocol": "udp", "port": 3478}
            ]}})
    }

    #[test]
    fn every_forward_gets_its_own_loopback_and_internal_port() {
        let plan = ingress_plan(&rendered()).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!((plan[0].loopback, plan[0].internal_port, plan[0].ingress_ip.as_str()), ("127.0.0.3", 20443, "10.54.254.4"));
        assert_eq!((plan[1].protocol.as_str(), plan[1].internal_port), ("udp", 23478));
    }

    #[test]
    fn every_port_is_also_opened_on_127_0_0_1_for_windows() {
        let args = passt_forward_args(&ingress_plan(&rendered()).unwrap());
        assert_eq!(args, ["-t", "127.0.0.3/443:20443", "-t", "127.0.0.1/443:20443", "-u", "127.0.0.3/3478:23478", "-u", "127.0.0.1/3478:23478"]);
    }

    #[test]
    fn high_public_ports_use_a_valid_lab_listener() {
        let mut value = rendered();
        value["router"]["public_forwards"] = json!([
            {"public_ip": "caddy", "protocol": "udp", "port": 51822}
        ]);
        let plan = ingress_plan(&value).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].internal_port, 31822);
        assert_eq!(
            passt_forward_args(&plan),
            ["-u", "127.0.0.3/51822:31822", "-u", "127.0.0.1/51822:31822"]
        );
        let text = ingress_rules(&plan, "10.0.2.15", "vmbr0");
        assert!(text.contains("udp dport 31822 dnat to 10.54.254.4:51822"));
    }

    #[test]
    fn a_role_without_an_ingress_address_is_an_error() {
        let mut value = rendered();
        value["router"]["public_forwards"] = json!([{"public_ip": "kubernetes", "protocol": "tcp", "port": 25}]);
        assert!(ingress_plan(&value).is_err());
    }

    #[test]
    fn rules_send_the_internal_port_to_the_ingress_address_and_original_port() {
        let text = ingress_rules(&ingress_plan(&rendered()).unwrap(), "10.0.2.15", "vmbr0");
        assert!(text.contains("iifname \"vmbr0\" ip daddr 10.0.2.15 tcp dport 20443 dnat to 10.54.254.4:443"));
        assert!(text.contains("udp dport 23478 dnat to 10.54.254.4:3478"));
    }
}
