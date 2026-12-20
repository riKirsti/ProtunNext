use super::*;
use crate::api::local_agent::UserIspEndpoint;
use proton_vpn_local_agent::Value;

#[test]
fn connected_state_splits_remote_real_without_changing_original_address() {
    let mut account = Account::default();
    assert!(matches!(
        account.accept(Notice::Agent(AgentEvent::Connected)),
        Action::Continue
    ));
    let peer = PeerConnectionInfo {
        peer_id: "synthetic-peer".into(),
        entry_ip: IpAddress("192.0.2.1".parse().unwrap()),
        protocol: Protocol::WireguardUdp,
        port: 443,
    };

    // Reuse connected state so that every update must replace the previous endpoint.
    for (reported, expected) in [
        (
            Some("198.51.100.3:4261"),
            Some(("198.51.100.3", Some(4261))),
        ),
        (Some("198.51.100.3"), Some(("198.51.100.3", None))),
        (
            Some("[2001:db8::7]:65535"),
            Some(("2001:db8::7", Some(65535))),
        ),
        (Some("2001:db8::7:443"), Some(("2001:db8::7:443", None))),
        (Some("198.51.100.3:65536"), None),
        (
            Some("[2001:db8::7]:8000"),
            Some(("2001:db8::7", Some(8000))),
        ),
        (None, None),
    ] {
        assert!(matches!(
            account.accept(Notice::Agent(AgentEvent::Value(Value::InfoRemoteReal(
                reported.map(str::to_owned),
            )))),
            Action::Continue
        ));
        let ConnectionState::Connected {
            agent_info: Some(info),
            ..
        } = account.connection_state(peer.clone())
        else {
            panic!("expected connected state with server details");
        };
        assert_eq!(info.user_isp_ip.as_deref(), reported);
        assert_eq!(
            info.user_isp_endpoint(),
            expected.map(|(ip, port)| UserIspEndpoint {
                ip: IpAddress(ip.parse().unwrap()),
                port,
            }),
        );
    }
}
