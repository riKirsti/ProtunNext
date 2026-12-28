use protun_next::api::local_agent::AgentConnectionInfo;

fn connection(raw: &str) -> AgentConnectionInfo {
    AgentConnectionInfo {
        user_isp_ip: Some(raw.into()),
        ..Default::default()
    }
}

#[test]
fn preserves_endpoint_semantics() {
    for row in include_str!("fixtures/endpoint-v5.txt").lines() {
        let fields: Vec<_> = row.split_whitespace().collect();
        let [raw, address, port] = fields[..] else {
            panic!("invalid vector")
        };
        let endpoint = connection(raw).user_isp_endpoint();
        assert_eq!(
            endpoint.map(|e| e.ip.0),
            (address != "-").then(|| address.parse().unwrap())
        );
        assert_eq!(
            endpoint.and_then(|e| e.port),
            (port != "-").then(|| port.parse().unwrap())
        );
    }
    for host in ["192.0.2.9", "[2001:db8::7]"] {
        for port in [0, 1, 65535] {
            assert_eq!(
                connection(&format!("{host}:{port}"))
                    .user_isp_endpoint()
                    .unwrap()
                    .port,
                Some(port)
            );
        }
        for invalid in ["", "-1", "65536", "80/path"] {
            assert!(
                connection(&format!("{host}:{invalid}"))
                    .user_isp_endpoint()
                    .is_none()
            );
        }
    }
}

#[test]
fn debug_hides_even_unparseable_endpoints() {
    for raw in [
        "192.0.2.9:61523",
        "[2001:db8::9]:61523",
        "private-invalid-value",
    ] {
        let info = connection(raw);
        let output = format!("{info:#?} {:?}", info.user_isp_endpoint());
        for secret in ["192.0.2.9", "2001:db8", "61523", "private-invalid-value"] {
            assert!(!output.contains(secret));
        }
    }
}
