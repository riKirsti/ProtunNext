use super::types::{AgentConnectionInfo, IpAddress};
use std::{fmt, net::SocketAddr};

/// The IP address and optional source port reported by the Local Agent.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct UserIspEndpoint {
    pub ip: IpAddress,
    pub port: Option<u16>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl AgentConnectionInfo {
    /// Accepts bare IPv4 and IPv6 addresses, IPv4 with a port, and bracketed
    /// IPv6 with a port. A missing or malformed address has no parsed endpoint.
    pub fn user_isp_endpoint(&self) -> Option<UserIspEndpoint> {
        let address = self.user_isp_ip.as_deref()?;
        if let Ok(ip) = address.parse() {
            return Some(UserIspEndpoint {
                ip: IpAddress(ip),
                port: None,
            });
        }
        let socket: SocketAddr = address.parse().ok()?;
        Some(UserIspEndpoint {
            ip: IpAddress(socket.ip()),
            port: Some(socket.port()),
        })
    }
}

const REDACTED: &str = "<redacted>";

impl fmt::Debug for UserIspEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserIspEndpoint")
            .field("ip", &REDACTED)
            .field("port", &self.port.map(|_| REDACTED))
            .finish()
    }
}

impl fmt::Debug for AgentConnectionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let port = self.user_isp_endpoint().and_then(|endpoint| endpoint.port);
        f.debug_struct("AgentConnectionInfo")
            .field("server_exit_v4", &self.server_exit_v4)
            .field("server_exit_v6", &self.server_exit_v6)
            .field("server_mtu", &self.server_mtu)
            .field("user_isp_ip", &self.user_isp_ip.as_ref().map(|_| REDACTED))
            .field("user_isp_ip_port", &port.map(|_| REDACTED))
            .field("user_isp_country_code", &self.user_isp_country_code)
            .field(
                "user_isp_name",
                &self.user_isp_name.as_ref().map(|_| REDACTED),
            )
            .field(
                "user_isp_coordinates",
                &self.user_isp_coordinates.as_ref().map(|_| REDACTED),
            )
            .field("restrictions", &self.restrictions)
            .field("groups", &self.groups)
            .field("settings", &self.settings)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::local_agent::Coordinates;

    const ISP_FIELDS: [&str; 4] = [
        "user_isp_ip",
        "user_isp_ip_port",
        "user_isp_name",
        "user_isp_coordinates",
    ];

    #[test]
    fn debug_redacts_present_isp_details() {
        let info = AgentConnectionInfo {
            user_isp_ip: Some("[2001:db8::23]:49152".into()),
            user_isp_country_code: Some("NZ".into()),
            user_isp_name: Some("Synthetic ISP".into()),
            user_isp_coordinates: Some(Coordinates {
                latitude: -41.25,
                longitude: 174.75,
            }),
            ..Default::default()
        };
        for output in [format!("{info:?}"), format!("{info:#?}")] {
            for value in ["2001:db8::23", "49152", "Synthetic ISP", "-41.25", "174.75"] {
                assert!(!output.contains(value), "Debug exposed an ISP detail");
            }
            assert!(output.contains("\"NZ\""));
        }
        let output = format!("{info:?}");
        for field in ISP_FIELDS {
            assert!(output.contains(&format!("{field}: Some(\"<redacted>\")")));
        }
        let endpoint = info.user_isp_endpoint().unwrap();
        let output = format!("{endpoint:?}");
        assert!(!output.contains("2001:db8::23"));
        assert!(!output.contains("49152"));
    }

    #[test]
    fn debug_distinguishes_unset_isp_details() {
        let output = format!("{:?}", AgentConnectionInfo::default());
        for field in ISP_FIELDS {
            assert!(output.contains(&format!("{field}: None")));
        }
    }
}
