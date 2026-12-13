//! Account service ownership and server-observed state; worker changes stay in the supervisor.
use crate::{
    Result,
    api::{
        account::{Command, Notice, Service},
        agent_state::AgentState,
        internal::InternalConnector,
        types::*,
    },
};
use proton_vpn_local_agent::managed::ManagedLocalAgentEvent as AgentEvent;
use std::sync::Arc;
use zeroize::Zeroizing;

pub(super) enum Action {
    Continue,
    Event(Event),
    Rekey,
    Retry,
    Fatal,
}

#[derive(Default)]
pub(super) struct Account {
    service: Option<Service>,
    connector: Option<InternalConnector>,
    peer: Option<PeerInfo>,
    state: AgentState,
    pending_fork: Option<Zeroizing<ForkSelectorInfo>>,
}
impl Account {
    pub fn attach(
        &mut self,
        connector: InternalConnector,
        mode: &ConnectionMode,
        cache: &Arc<dyn PersistentCache>,
    ) -> Result<()> {
        self.connector = Some(connector);
        self.start(mode, cache)
    }
    fn start(&mut self, mode: &ConnectionMode, cache: &Arc<dyn PersistentCache>) -> Result<()> {
        if self.service.is_none() {
            let service = Service::start_waiting(
                self.connector
                    .as_ref()
                    .expect("initialized control network")
                    .clone(),
                mode.clone(),
                cache.clone(),
            )?;
            if let Some(info) = self.pending_fork.take() {
                service.send(Command::Fork(info));
            }
            self.service = Some(service);
        }
        Ok(())
    }
    pub fn restart(
        &mut self,
        mode: &ConnectionMode,
        cache: &Arc<dyn PersistentCache>,
    ) -> Result<()> {
        self.service = None;
        self.state = Default::default();
        self.start(mode, cache)
    }
    pub fn stop(&mut self) {
        // Drop/join the service before releasing its connector and control network.
        self.service = None;
        self.connector = None;
    }
    pub fn update_peer(&mut self, peer: &PeerInfo) {
        if self.peer.as_ref().is_none_or(|previous| {
            previous.server_ip != peer.server_ip
                || previous.server_public_key != peer.server_public_key
                || previous.server_name != peer.server_name
        }) {
            self.state = Default::default();
        }
        self.peer = Some(peer.clone());
        if let Some(service) = &self.service {
            service.send(Command::Peer(peer.clone()));
        }
    }
    fn send(&self, command: Command) {
        if let Some(service) = &self.service {
            service.send(command);
        }
    }
    pub fn settings(&self, mode: &ConnectionMode, active: Option<&PeerInfo>) {
        if let (Some(service), ConnectionMode::LocalAgent { settings, .. }) = (&self.service, mode)
        {
            service.send(Command::Settings(
                settings.clone(),
                active.and_then(|p| p.exit_label.clone()),
            ));
        }
    }
    pub fn invalidate(&self) {
        self.send(Command::Invalidate);
    }
    pub fn request_stats(&self) {
        self.send(Command::Stats);
    }
    pub fn fork(&mut self, info: Zeroizing<ForkSelectorInfo>) {
        if let Some(service) = &self.service {
            service.send(Command::Fork(info));
        } else {
            self.pending_fork = Some(info);
        }
    }
    pub fn connection_state(&self, peer: PeerConnectionInfo) -> ConnectionState {
        self.state.state(peer)
    }
    pub fn next_action(&mut self) -> Option<Action> {
        self.service
            .as_ref()
            .and_then(Service::try_recv)
            .map(|notice| self.accept(notice))
    }
    fn accept(&mut self, notice: Notice) -> Action {
        match notice {
            Notice::Event(event) => return Action::Event(event),
            Notice::CertificateUnavailable => self.state.disconnect(),
            Notice::Fatal => return Action::Fatal,
            Notice::Rekey => return Action::Rekey,
            Notice::Agent(event) => match event {
                AgentEvent::Value(value) => {
                    if let Some(event) = self.state.accept(value) {
                        return Action::Event(event);
                    }
                }
                AgentEvent::Connected => self.state.connected = true,
                AgentEvent::Connecting | AgentEvent::NewCertificateNeeded(_) => {
                    self.state.disconnect()
                }
                AgentEvent::ServerError(error) => {
                    if let Some(event) = AgentState::policy_error(&error) {
                        return Action::Event(event);
                    }
                }
                AgentEvent::ChangePeerNeeded | AgentEvent::ClientError(_) => return Action::Retry,
                AgentEvent::NewKeyNeeded(_) => {} // Service emits Rekey before forwarding.
            },
        }
        Action::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_stats_do_not_cross_agent_reconnects() {
        use proton_vpn_local_agent::Value::*;

        for boundary in [
            Notice::Agent(AgentEvent::Connecting),
            Notice::CertificateUnavailable,
        ] {
            let mut account = Account::default();
            let field = |value| Notice::Agent(AgentEvent::Value(value));
            account.accept(Notice::Agent(AgentEvent::Connected));
            account.accept(field(StatsBytesReceived(Some(99))));
            account.accept(boundary);
            account.accept(Notice::Agent(AgentEvent::Connected));
            for value in [
                StatsBytesSent(Some(20)),
                StatsNetshieldBlockCountMalicious(None),
                StatsNetshieldBlockCountAds(None),
                StatsNetshieldBlockCountTracking(None),
                StatsNetshieldBlockCountAdult(None),
            ] {
                assert!(matches!(account.accept(field(value)), Action::Continue));
            }
            assert!(matches!(
                account.accept(field(StatsBytesReceived(Some(10)))),
                Action::Event(Event::LocalAgentStats {
                    bytes_received: Some(10),
                    bytes_sent: Some(20),
                    ..
                })
            ));
        }
    }

    #[test]
    fn interface_updates_do_not_reapply_account_settings() {
        use super::super::{Command as SupervisorCommand, Notifications, Supervisor};

        let settings = LocalAgentSettings {
            split_tcp: Some(true),
            ..Default::default()
        };
        let mut supervisor = Supervisor::new(
            InitialConnectionConfig {
                peers: Vec::new(),
                network_available: false,
                pcap_file: None,
                connection_mode: ConnectionMode::LocalAgent {
                    user_agent: "fixture".into(),
                    app_version: "fixture".into(),
                    settings: LocalAgentSettings::default(),
                    muon_env: MuonEnv::Prod,
                    certificate_duration: None,
                },
                sni_strategy: SniStrategy::Random,
            },
            None,
            Arc::new(crate::api::cache::MemoryCache::default()),
            Notifications::new(Box::new(|_| {}), Box::new(|_| {})),
        );
        let (service, mut commands, notices) = Service::command_probe();
        supervisor.account.service = Some(service);
        supervisor.start_offline().unwrap();
        let generation = supervisor.worker.as_ref().unwrap().request_stats();

        supervisor
            .command(SupervisorCommand::Update(ConfigUpdate::default()))
            .unwrap();
        #[cfg(unix)]
        supervisor
            .command(SupervisorCommand::Update(ConfigUpdate {
                tun: Some(TunStreamInfo::NoTun),
                ..Default::default()
            }))
            .unwrap();
        assert!(commands.is_empty());

        supervisor
            .command(SupervisorCommand::Update(ConfigUpdate {
                settings: Some(settings.clone()),
                ..Default::default()
            }))
            .unwrap();
        assert!(
            matches!(commands.try_recv(), Ok(Command::Settings(applied, None)) if applied == settings)
        );
        notices
            .send(Notice::Agent(AgentEvent::ServerError(
                proton_vpn_local_agent::managed::ServerError::SplitTcpPolicyRefused,
            )))
            .unwrap();
        supervisor.poll_account().unwrap();
        assert_eq!(
            supervisor.worker.as_ref().unwrap().request_stats(),
            generation + 1
        );
        notices
            .send(Notice::Agent(AgentEvent::ChangePeerNeeded))
            .unwrap();
        supervisor.poll_account().unwrap();
        assert!(supervisor.worker.is_none());
        supervisor
            .command(SupervisorCommand::Update(ConfigUpdate {
                peers: Some(vec![peer()]),
                ..Default::default()
            }))
            .unwrap();
        assert!(
            matches!(commands.try_recv(), Ok(Command::Settings(applied, None)) if applied == settings)
        );
        assert!(commands.is_empty());
    }

    fn peer() -> PeerInfo {
        PeerInfo {
            peer_id: "fixture".into(),
            server_ip: IpAddress("192.0.2.1".parse().unwrap()),
            server_public_key: WgPeerPublicKey([9; 32]),
            udp_ports: vec![7],
            tcp_ports: vec![],
            tls_ports: vec![],
            priority: 0,
            exit_label: None,
            server_name: Some("example.com".into()),
        }
    }
    #[test]
    fn same_agent_identity_keeps_observed_state_but_changed_identity_clears_it() {
        let mut account = Account::default();
        let mut peer = peer();
        account.update_peer(&peer);
        account.state.connected = true;
        account.state.info.settings.port_forwarding = Some(true);
        peer.peer_id = "renamed".into();
        peer.exit_label = Some("requested".into());
        account.update_peer(&peer);
        assert!(account.state.connected);
        assert_eq!(account.state.info.settings.port_forwarding, Some(true));
        peer.server_name = Some("different.example.com".into());
        account.update_peer(&peer);
        assert!(!account.state.connected);
        assert_eq!(account.state.info.settings.port_forwarding, None);
    }
    fn connection_info(peer: &PeerInfo) -> PeerConnectionInfo {
        PeerConnectionInfo {
            peer_id: peer.peer_id.clone(),
            entry_ip: peer.server_ip,
            protocol: Protocol::WireguardUdp,
            port: 7,
        }
    }
    fn other_server() -> PeerInfo {
        PeerInfo {
            server_ip: IpAddress("192.0.2.2".parse().unwrap()),
            server_name: Some("other.example.com".into()),
            ..peer()
        }
    }
    #[test]
    fn peer_change_clears_jails_of_the_previous_peer() {
        let mut account = Account::default();
        let first = peer();
        account.update_peer(&first);
        account.accept(Notice::Agent(AgentEvent::Connected));
        account.accept(Notice::Agent(AgentEvent::Value(
            proton_vpn_local_agent::Value::Jails(Some(proton_vpn_local_agent::types::Jails(
                std::collections::HashSet::from([proton_vpn_local_agent::types::Jail::ToHandle(
                    proton_vpn_local_agent::types::ToHandleJail::PolicyViolation1(
                        "low plan".into(),
                    ),
                )]),
            ))),
        )));
        assert!(matches!(
            account.connection_state(connection_info(&first)),
            ConnectionState::ConnectingToLocalAgent {
                wait_reason: Some(AgentConnectionWaitReason::HardJailed { .. }),
                ..
            }
        ));

        // The user moves to a server that the plan covers.
        let second = other_server();
        account.update_peer(&second);
        assert!(matches!(
            account.connection_state(connection_info(&second)),
            ConnectionState::ConnectingToLocalAgent {
                wait_reason: None,
                ..
            }
        ));
        account.accept(Notice::Agent(AgentEvent::Connected));
        assert!(matches!(
            account.connection_state(connection_info(&second)),
            ConnectionState::Connected { .. }
        ));
    }
    #[test]
    fn peer_change_discards_stats_replies_of_the_previous_peer() {
        use proton_vpn_local_agent::Value::*;
        let mut account = Account::default();
        let field = |value| Notice::Agent(AgentEvent::Value(value));
        account.update_peer(&peer());
        account.accept(Notice::Agent(AgentEvent::Connected));
        for value in [
            StatsBytesSent(Some(1000)),
            StatsBytesReceived(Some(2000)),
            StatsNetshieldBlockCountMalicious(Some(10)),
            StatsNetshieldBlockCountTracking(Some(10)),
            StatsNetshieldBlockCountAdult(Some(10)),
        ] {
            assert!(matches!(account.accept(field(value)), Action::Continue));
        }

        account.update_peer(&other_server());
        account.accept(Notice::Agent(AgentEvent::Connected));
        let events: Vec<Event> = [
            StatsBytesSent(Some(1)),
            StatsBytesReceived(Some(2)),
            StatsNetshieldBlockCountAds(Some(0)),
            StatsNetshieldBlockCountMalicious(Some(0)),
            StatsNetshieldBlockCountTracking(Some(0)),
            StatsNetshieldBlockCountAdult(Some(0)),
        ]
        .into_iter()
        .filter_map(|value| match account.accept(field(value)) {
            Action::Event(event) => Some(event),
            _ => None,
        })
        .collect();
        // Every counter must come from the new server.
        assert!(
            matches!(
                events.as_slice(),
                [Event::LocalAgentStats {
                    bytes_sent: Some(1),
                    bytes_received: Some(2),
                    ads_blocked: Some(0),
                    malicious_blocked: Some(0),
                    trackers_blocked: Some(0),
                    adult_content_blocked: Some(0),
                    ..
                }]
            ),
            "stats event mixes two servers: {events:?}"
        );
    }
    #[test]
    fn chosen_exit_label_reaches_the_local_agent() {
        let (service, mut commands, _notices) = Service::command_probe();
        let account = Account {
            service: Some(service),
            ..Default::default()
        };
        let mode = ConnectionMode::LocalAgent {
            user_agent: "fixture".into(),
            app_version: "fixture".into(),
            settings: LocalAgentSettings::default(),
            muon_env: MuonEnv::Prod,
            certificate_duration: None,
        };
        // The user picked one exit of this server.
        let with_exit = PeerInfo {
            exit_label: Some("7".into()),
            ..peer()
        };
        account.settings(&mode, Some(&with_exit));
        let Ok(Command::Settings(settings, label)) = commands.try_recv() else {
            panic!("settings were not sent to the local agent");
        };
        assert_eq!(label.as_deref(), Some("7"));
        assert_eq!(
            crate::api::agent_state::settings(&settings, label).label,
            Some("7".to_string())
        );

        // Without a pick, the server chooses the exit.
        account.settings(&mode, Some(&peer()));
        let Ok(Command::Settings(settings, label)) = commands.try_recv() else {
            panic!("settings were not sent to the local agent");
        };
        assert_eq!(label, None);
        assert_eq!(
            crate::api::agent_state::settings(&settings, label).label,
            None
        );
    }
    #[test]
    fn account_notices_keep_retry_rekey_and_disconnect_effects_distinct() {
        let mut account = Account::default();
        assert!(matches!(
            account.accept(Notice::Agent(AgentEvent::Connected)),
            Action::Continue
        ));
        assert!(account.state.connected);
        assert!(matches!(
            account.accept(Notice::CertificateUnavailable),
            Action::Continue
        ));
        assert!(!account.state.connected);
        assert!(matches!(
            account.accept(Notice::Agent(AgentEvent::ChangePeerNeeded)),
            Action::Retry
        ));
        assert!(matches!(account.accept(Notice::Rekey), Action::Rekey));
        assert!(matches!(account.accept(Notice::Fatal), Action::Fatal));
        let event = Event::LocalAgentError {
            error: ErrorEvent::ForkSelectorNeeded,
        };
        assert!(matches!(
            account.accept(Notice::Event(event)),
            Action::Event(Event::LocalAgentError {
                error: ErrorEvent::ForkSelectorNeeded
            })
        ));
    }
}
