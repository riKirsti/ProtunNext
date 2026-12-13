//! One-shot account operations for hosts without an active tunnel.
//! The supervisor owns connected sessions. A background worker takes a writer
//! lease and stages key rotation separately until the issuer accepts the key.
use super::{
    account,
    account_material::{self as material, CookiesStore, Store},
    cache::{self, MemoryCache},
    coordination::{Coordination, Coordinator},
    host::{Executor, Host},
    keys::Identity,
    types::*,
};
use proton_vpn_rcrl::{
    RefreshError, Urgency,
    types::{Certificate, Ed25519PublicKey},
};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CertificateRefreshConfig {
    pub user_agent: String,
    pub app_version: String,
    pub muon_env: MuonEnv,
    pub certificate_duration: Option<CertificateDuration>,
}

#[cfg_attr(feature = "uniffi", uniffi::export(callback_interface))]
pub trait RefreshPolicy: Send + Sync {
    fn should_schedule_refresh(&self, user_id: String) -> bool;
}

#[derive(Debug, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CertificateRefreshResult {
    Disabled,
    SessionNeeded,
    Cancelled,
    SkippedConnectionActive,
    NotDue {
        next_attempt_at: u64,
    },
    Failed {
        error: ErrorEvent,
        retryable: bool,
        next_attempt_at: Option<u64>,
    },
    Success {
        refresh_at: u64,
        expires_at: u64,
        next_attempt_at: Option<u64>,
    },
}

use CertificateRefreshResult as Outcome;
const HALF_HOUR: u64 = 30 * 60;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn schedule(cert: &Certificate, time: u64, retry: Option<u64>) -> Option<u64> {
    let end = cert.valid_until;
    let gap = cert
        .issue_time
        .map(|start| (end.saturating_sub(start) / 5).clamp(1, HALF_HOUR))
        .unwrap_or(HALF_HOUR);
    match retry {
        None => Some(
            time.saturating_add(gap)
                .max(cert.refresh_time.unwrap_or(end)),
        ),
        Some(delay) => {
            let remaining = end.checked_sub(time)?;
            let wait = (remaining / 2).max(delay);
            (wait != 0 && wait <= remaining.checked_sub(gap)?).then(|| time + wait)
        }
    }
}

fn due(cache: &dyn PersistentCache) -> Option<u64> {
    material::load_certificate(cache)
        .ok()
        .flatten()
        .map(|c| c.refresh_time.unwrap_or(c.valid_until))
}

enum Job {
    Scheduled,
    Manual(bool),
    Login(Zeroizing<ForkSelectorInfo>),
}

#[derive(Debug)]
struct Failure(ErrorEvent, Option<u64>);
impl Failure {
    fn internal() -> Self {
        Self(ErrorEvent::CertificateRefreshFatalError, Some(0))
    }
    fn invalid() -> Self {
        Self(ErrorEvent::CertificateRefreshFatalError, None)
    }
    fn account(notice: account::Notice, retry: Option<u64>) -> Self {
        if let account::Notice::Event(Event::LocalAgentError { error }) = notice {
            Self(error, retry)
        } else {
            Self::internal()
        }
    }
    fn finish(self, cache: &dyn PersistentCache, time: u64) -> Outcome {
        let next_attempt_at = self
            .1
            .and_then(|delay| match material::load_certificate(cache) {
                Ok(Some(cert)) if cert.valid_until > time => schedule(&cert, time, Some(delay)),
                _ => time.checked_add(HALF_HOUR.max(delay)),
            });
        Outcome::Failed {
            error: self.0,
            retryable: self.1.is_some(),
            next_attempt_at,
        }
    }
}

#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct CertificateManager {
    options: CertificateRefreshConfig,
    locks: Arc<Coordinator>,
    policy: Box<dyn RefreshPolicy>,
    clock: fn() -> u64,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl CertificateManager {
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(
        config: CertificateRefreshConfig,
        coordinator: Arc<Coordinator>,
        refresh_policy: Box<dyn RefreshPolicy>,
    ) -> Arc<Self> {
        Arc::new(Self {
            options: config,
            locks: coordinator,
            policy: refresh_policy,
            clock: now,
        })
    }
    pub fn next_refresh_at(&self, user_id: String, cache: Box<dyn PersistentCache>) -> Option<u64> {
        if self.policy.should_schedule_refresh(user_id) {
            Some(due(&*cache).unwrap_or_else(self.clock))
        } else {
            None
        }
    }
    pub fn clear_cache(&self, user_id: String, cache: Box<dyn PersistentCache>) {
        self.scope(user_id).erase(&*cache)
    }
    pub fn run_scheduled(&self, user_id: String, cache: Box<dyn PersistentCache>) -> Outcome {
        if !self.policy.should_schedule_refresh(user_id.clone()) {
            return Outcome::Disabled;
        }
        if let Some(next_attempt_at) = due(&*cache).filter(|at| *at > (self.clock)()) {
            return Outcome::NotDue { next_attempt_at };
        }
        self.execute(user_id, cache, Job::Scheduled)
    }
    pub fn force_refresh(
        &self,
        user_id: String,
        cache: Box<dyn PersistentCache>,
        invalidate: bool,
    ) -> Outcome {
        self.execute(user_id, cache, Job::Manual(invalidate))
    }
    pub fn feed_selector(
        &self,
        user_id: String,
        cache: Box<dyn PersistentCache>,
        selector: ForkSelectorInfo,
    ) -> Outcome {
        self.execute(user_id, cache, Job::Login(Zeroizing::new(selector)))
    }
}

impl CertificateManager {
    fn scope(&self, user_id: String) -> Coordination {
        Coordination {
            user_id,
            coordinator: self.locks.clone(),
        }
    }

    fn execute(&self, user: String, cache: Box<dyn PersistentCache>, job: Job) -> Outcome {
        let scope = self.scope(user);
        let enabled = || self.policy.should_schedule_refresh(scope.user_id.clone());
        let store: Arc<dyn PersistentCache> = cache.into();
        let failure = || Failure::internal().finish(&*store, (self.clock)());
        let run = || {
            let Ok(_lease) = scope.write_slot() else {
                return failure();
            };
            match scope.busy() {
                Ok(true) => return Outcome::SkippedConnectionActive,
                Err(_) => return failure(),
                _ => {}
            }
            if matches!(job, Job::Scheduled) {
                if !enabled() {
                    return Outcome::Disabled;
                }
                if let Some(at) = due(&*store).filter(|&at| at > (self.clock)()) {
                    return Outcome::NotDue {
                        next_attempt_at: at,
                    };
                }
            }
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return failure();
            };
            let tasks = tokio::task::LocalSet::new();
            let answer = tasks.block_on(&runtime, async {
                let mut checks = tokio::time::interval(Duration::from_millis(20));
                checks.tick().await;
                let work = self.issue(store.clone(), job);
                tokio::pin!(work);
                let deadline = tokio::time::sleep(Duration::from_secs(150));
                tokio::pin!(deadline);
                loop {
                    tokio::select! {
                        biased;
                        _ = checks.tick() => match scope.busy() {
                            Ok(true) => break Outcome::Cancelled,
                            Ok(false) => (),
                            Err(_) => break failure(),
                        },
                        _ = &mut deadline => break failure(),
                        answer = &mut work => break answer.unwrap_or_else(|e| e.finish(&*store, (self.clock)())),
                    }
                }
            });
            drop(tasks);
            runtime.shutdown_background();
            answer
        };
        // Reuse a blocking caller's thread. Only an async host requires isolation
        // from an already-entered runtime.
        let mut result = if tokio::runtime::Handle::try_current().is_err() {
            run()
        } else {
            std::thread::scope(|threads| {
                std::thread::Builder::new()
                    .name("protun-next-renew".into())
                    .spawn_scoped(threads, run)
                    .ok()
                    .and_then(|t| t.join().ok())
                    .unwrap_or_else(failure)
            })
        };
        if !enabled() {
            match &mut result {
                Outcome::Failed {
                    next_attempt_at, ..
                }
                | Outcome::Success {
                    next_attempt_at, ..
                } => *next_attempt_at = None,
                Outcome::NotDue { .. } => return Outcome::Disabled,
                _ => {}
            }
        }
        result
    }

    async fn issue(&self, store: Arc<dyn PersistentCache>, job: Job) -> Result<Outcome, Failure> {
        let config = &self.options;
        let app = muon::App::new(config.app_version.clone())
            .map_err(|_| Failure::invalid())?
            .with_user_agent(config.user_agent.clone());
        let env = material::environment(&config.muon_env).map_err(|_| Failure::invalid())?;
        let cookies = CookiesStore::default();
        let login = matches!(job, Job::Login(_));
        let session_cache: Arc<dyn PersistentCache> = if login {
            Arc::new(MemoryCache::default())
        } else {
            store.clone()
        };
        let client = muon::Client::builder(app, env)
            .with_operating_system(Host::default(), rand::rng())
            .with_local_executor(Executor)
            .with_cookie_store(cookies.clone())
            .with_persistence(Store(session_cache.clone()))
            .register_sdk(proton_vpn_rcrl::sdk())
            .build()
            .map_err(|_| Failure::invalid())?;
        if matches!(job, Job::Manual(true)) {
            store.remove(CacheKey::Certificate)
        }
        let auth_error = |err: muon::Error| {
            Failure::account(account::muon_error(ApiEndpoint::Auth, &err), Some(0))
        };
        let session = if let Job::Login(input) = job {
            *cookies.0.lock().unwrap() = Some(Zeroizing::new(input.cookies.clone()));
            let pending = client
                .new_session_without_credentials(())
                .await
                .map_err(auth_error)?;
            match pending
                .auth()
                .from_fork()
                .with_selector(&input.selector)
                .await
            {
                muon::auth::WithSelectorFlow::Ok(session, _) => session,
                muon::auth::WithSelectorFlow::Failed { reason, .. } => {
                    let error: muon::Error = reason.into();
                    if error
                        .http_code()
                        .is_some_and(|s| s.is_client_error() && s.as_u16() != 429)
                    {
                        return Ok(Outcome::SessionNeeded);
                    }
                    return Err(auth_error(error));
                }
            }
        } else {
            let Some(session) = client.get_session(()).await else {
                store.remove(CacheKey::ApiSession);
                return Ok(Outcome::SessionNeeded);
            };
            session
        };
        let mut pair = KeyPair::load(&*store)?;
        for attempt in 0..2 {
            let public = pair.identity.public_pem().map_err(|_| Failure::invalid())?;
            let response = proton_vpn_rcrl::fetch_certificate(
                Some(session.clone()),
                Ed25519PublicKey::new(public),
                account::refresh_settings(config.certificate_duration),
                Urgency::urgent(),
            )
            .await;
            match response.result {
                Ok(issued) => {
                    if login {
                        let token = cache::load(&*session_cache, CacheKey::ApiSession)
                            .map_err(|_| Failure::internal())?
                            .ok_or_else(Failure::internal)?;
                        store.put(CacheKey::ApiSession, token.to_vec());
                    }
                    return pair.commit(&*store, issued, (self.clock)());
                }
                Err(RefreshError::KeyRejected(_)) if attempt == 0 => pair = KeyPair::fresh()?,
                Err(RefreshError::SessionRejected(_)) => {
                    if !login {
                        store.remove(CacheKey::ApiSession)
                    }
                    return Ok(Outcome::SessionNeeded);
                }
                Err(RefreshError::Retried(err)) => {
                    use proton_vpn_rcrl::error::RetriedError::*;
                    let retry = Some(err.retry_after().unwrap_or_default().as_secs());
                    let at = ApiEndpoint::CertificateRefresh;
                    let detail = match err {
                        Reply(reply) => account::reply_error(at, &reply),
                        Transport(e) | TokenRefresh(e) | RequestBuilding(e) => {
                            account::muon_error(at, &e)
                        }
                        _ => return Err(Failure::internal()),
                    };
                    return Err(Failure::account(detail, retry));
                }
                Err(_) => return Err(Failure::invalid()),
            }
        }
        Err(Failure::invalid())
    }
}

struct KeyPair {
    identity: Identity,
    replace: bool,
}
impl KeyPair {
    fn load(store: &dyn PersistentCache) -> Result<Self, Failure> {
        let pem = cache::load(store, CacheKey::PrivateKey).map_err(|_| Failure::internal())?;
        match pem.and_then(|bytes| Identity::from_pem(&bytes).ok()) {
            Some(identity) => Ok(Self {
                identity,
                replace: false,
            }),
            None => Self::fresh(),
        }
    }
    fn fresh() -> Result<Self, Failure> {
        Identity::generate(&MemoryCache::default())
            .map(|identity| Self {
                identity,
                replace: true,
            })
            .map_err(|_| Failure::internal())
    }
    fn commit(
        self,
        store: &dyn PersistentCache,
        issued: Certificate,
        time: u64,
    ) -> Result<Outcome, Failure> {
        let encoded = material::encode_certificate(&issued);
        let parsed = material::decode_certificate(&encoded).map_err(|_| Failure::invalid())?;
        if self.replace {
            let secret = self
                .identity
                .private_pem()
                .map_err(|_| Failure::internal())?;
            store.remove(CacheKey::Certificate);
            store.put(CacheKey::PrivateKey, secret.as_bytes().to_vec());
        }
        store.put(CacheKey::Certificate, encoded);
        Ok(Outcome::Success {
            refresh_at: parsed.refresh_time.unwrap_or(parsed.valid_until),
            expires_at: parsed.valid_until,
            next_attempt_at: schedule(&parsed, time, None),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Policy(bool);
    impl RefreshPolicy for Policy {
        fn should_schedule_refresh(&self, _: String) -> bool {
            self.0
        }
    }
    fn manager(root: &std::path::Path, enabled: bool) -> CertificateManager {
        CertificateManager {
            options: CertificateRefreshConfig {
                app_version: "linux-vpn@1.0.0".into(),
                user_agent: "test".into(),
                muon_env: MuonEnv::Prod,
                certificate_duration: None,
            },
            locks: Coordinator::file_based(root.to_str().unwrap().into()),
            policy: Box::new(Policy(enabled)),
            clock: || 100,
        }
    }
    fn cert() -> Certificate {
        let pem = pkcs8::der::pem::encode_string(
            "CERTIFICATE",
            pkcs8::LineEnding::LF,
            include_bytes!("../../tests/fixtures/server-TEST-ONLY.der"),
        )
        .unwrap();
        let mut c = material::decode_certificate(pem.as_bytes()).unwrap();
        c.refresh_time = Some(300);
        c
    }
    #[test]
    fn retry_window_respects_margin_delay_and_overflow() {
        for lifetime in [10u64, 600, 9000, 86400, u64::MAX - 10] {
            let mut c = Certificate::new(String::new(), lifetime + 10);
            c.issue_time = Some(10);
            let gap = (lifetime / 5).clamp(1, 1800);
            for left in [0, 1, gap, gap * 2, lifetime] {
                let t = c.valid_until - left;
                for delay in [0, left / 2, left.saturating_sub(gap), left, u64::MAX] {
                    if let Some(at) = schedule(&c, t, Some(delay)) {
                        assert!(
                            at > t
                                && at - t >= delay
                                && at - t >= left / 2
                                && c.valid_until - at >= gap
                        );
                    } else {
                        assert!(left <= gap || left - gap < delay.max(left / 2));
                    }
                }
            }
            c.refresh_time = Some(1);
            assert_eq!(schedule(&c, 10, None), Some(10 + gap));
            c.refresh_time = Some(4000);
            assert_eq!(schedule(&c, 10, None), Some(4000));
        }
        let empty = MemoryCache::default();
        assert!(matches!(
            Failure::internal().finish(&empty, 1),
            Outcome::Failed {
                next_attempt_at: Some(1801),
                ..
            }
        ));
        assert!(matches!(
            Failure::invalid().finish(&empty, 1),
            Outcome::Failed {
                retryable: false,
                next_attempt_at: None,
                ..
            }
        ));
    }
    #[test]
    fn key_rotation_is_staged_until_certificate_validation() {
        let cache = MemoryCache::default();
        for broken in [false, true] {
            cache.clear_all();
            if broken {
                cache.put(CacheKey::PrivateKey, vec![1]);
            }
            let key = KeyPair::load(&cache).unwrap();
            let expected = key.identity.wireguard_key();
            assert!(key.replace);
            assert!(matches!(
                key.commit(&cache, cert(), 0),
                Ok(Outcome::Success {
                    refresh_at: 300,
                    ..
                })
            ));
            let loaded = KeyPair::load(&cache).unwrap();
            assert!(!loaded.replace);
            assert!(loaded.identity.wireguard_key() == expected);
            let new = KeyPair::fresh().unwrap();
            assert!(new.identity.wireguard_key() != expected);
            assert!(
                new.commit(&cache, Certificate::new("invalid".into(), 1), 0)
                    .is_err()
            );
            assert!(Identity::load_or_generate(&cache).unwrap().wireguard_key() == expected);
            assert_eq!(due(&cache), Some(300));
        }
    }
    #[test]
    fn scheduled_work_checks_policy_activity_and_persisted_time() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(dir.path(), true);
        let stored = || {
            let c = Box::new(MemoryCache::default());
            c.put(CacheKey::Certificate, material::encode_certificate(&cert()));
            c
        };
        assert_eq!(
            m.run_scheduled("a".into(), stored()),
            Outcome::NotDue {
                next_attempt_at: 300
            }
        );
        assert_eq!(
            m.next_refresh_at("a".into(), Box::new(MemoryCache::default())),
            Some(100)
        );
        let off = manager(dir.path(), false);
        assert_eq!(off.next_refresh_at("a".into(), stored()), None);
        assert_eq!(off.run_scheduled("a".into(), stored()), Outcome::Disabled);
        let scope = m.scope("a".into());
        let active = scope.enter_connection(&false.into()).unwrap();
        assert_eq!(
            m.force_refresh("a".into(), stored(), true),
            Outcome::SkippedConnectionActive
        );
        drop(active);
        assert_eq!(
            m.force_refresh("a".into(), stored(), false),
            Outcome::SessionNeeded
        );
        let mut invalid = manager(dir.path(), true);
        invalid.options.app_version.clear();
        assert!(matches!(
            invalid.force_refresh("a".into(), stored(), true),
            Outcome::Failed {
                retryable: false,
                ..
            }
        ));
    }
    #[test]
    fn logout_and_waiting_jobs_serialize_before_cache_access() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(dir.path(), true);
        let scope = m.scope("a".into());
        let writer = scope.write_slot().unwrap();
        let cache = MemoryCache::default();
        cache.put(CacheKey::ApiSession, vec![42]);
        std::thread::scope(|s| {
            let erase = s.spawn(|| scope.erase(&cache));
            let limit = std::time::Instant::now() + Duration::from_secs(2);
            while !scope.busy().unwrap() {
                assert!(std::time::Instant::now() < limit);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(cache.get(CacheKey::ApiSession).is_some());
            drop(writer);
            erase.join().unwrap();
            assert!(cache.get(CacheKey::ApiSession).is_none());
        });
        scope.erase(&cache);
        assert!(scope.write_slot().is_ok());
    }

    #[test]
    fn issue_over_loopback_retries_conflicts_once_and_cancels_on_connect() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        for mode in ["rotate", "conflict", "cancel", "expired", "selector"] {
            let dir = tempfile::tempdir().unwrap();
            let mut m = manager(dir.path(), true);
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            m.options.muon_env = MuonEnv::CustomServers {
                servers: vec![format!("http://{}/", listener.local_addr().unwrap())],
                api_pins: None,
                ar_pins: None,
            };
            m.options.app_version = "windows-vpn@4.1.0".into();
            let scope = m.scope("test".into());
            let cache = Arc::new(MemoryCache::default());
            let auth = muon::auth::Auth::internal(
                "PUBLIC-TEST-USER",
                "PUBLIC-TEST-UID",
                muon::auth::Tokens::access(
                    "PUBLIC-TEST-ACCESS",
                    "PUBLIC-TEST-REFRESH",
                    muon::auth::Scopes::new(["vpn".into()]),
                ),
            );
            cache.put(CacheKey::ApiSession, serde_json::to_vec(&auth).unwrap());
            let initial = Identity::load_or_generate(&*cache)
                .unwrap()
                .public_pem()
                .unwrap();
            let service = std::thread::spawn(move || {
                let deadline = std::time::Instant::now() + Duration::from_secs(7);
                let mut public = String::new();
                for attempt in 0..2 {
                    let (stream, _) = loop {
                        match listener.accept() {
                            Ok(connection) => break connection,
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    && std::time::Instant::now() < deadline =>
                            {
                                std::thread::sleep(Duration::from_millis(2))
                            }
                            Err(e) => panic!("fixture accept {e}"),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(4)))
                        .unwrap();
                    let mut reader = BufReader::new(stream);
                    let mut length = 0;
                    for line in reader.by_ref().lines() {
                        let line = line.unwrap();
                        if line.is_empty() {
                            break;
                        }
                        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ")
                        {
                            length = n.parse().unwrap()
                        }
                    }
                    if mode == "selector" {
                        let body = r#"{"Code":10013,"Error":"invalid"}"#;
                        write!(
                            reader.get_mut(),
                            "HTTP/1.1 422 Unprocessable Entity\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .unwrap();
                        break;
                    }
                    assert!((1..8192).contains(&length));
                    let mut bytes = vec![0; length];
                    reader.read_exact(&mut bytes).unwrap();
                    let fields: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    public = fields["ClientPublicKey"].as_str().unwrap().into();
                    assert_eq!(initial == public, attempt == 0);
                    if mode == "cancel" {
                        let _hold = scope.enter_connection(&false.into()).unwrap();
                        break;
                    }
                    let (status, json) = if mode == "expired" {
                        (
                            "422 Unprocessable Entity",
                            serde_json::json!({"Code":10013,"Error":"invalid"}),
                        )
                    } else if attempt == 0 || mode == "conflict" {
                        (
                            "409 Conflict",
                            serde_json::json!({"Code":2500,"Error":"in use"}),
                        )
                    } else {
                        let c = cert();
                        (
                            "200 OK",
                            serde_json::json!({"Code":1000,"Certificate":c.data,"ExpirationTime":c.valid_until,"RefreshTime":now()+600}),
                        )
                    };
                    let body = json.to_string();
                    write!(reader.get_mut(),"HTTP/1.1 {status}\r\nDate: {}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",httpdate::fmt_http_date(SystemTime::now()),body.len()).unwrap();
                    if mode == "expired" {
                        break;
                    }
                }
                public
            });
            let previous = cache.get(CacheKey::ApiSession);
            let result = if mode == "selector" {
                m.feed_selector(
                    "test".into(),
                    Box::new(Shared(cache.clone())),
                    ForkSelectorInfo {
                        selector: "PUBLIC-TEST-SELECTOR".into(),
                        cookies: Cookies { items: vec![] },
                    },
                )
            } else {
                m.execute(
                    "test".into(),
                    Box::new(Shared(cache.clone())),
                    Job::Manual(false),
                )
            };
            let last = service.join().unwrap();
            match mode {
                "selector" => {
                    assert_eq!(result, Outcome::SessionNeeded);
                    assert!(cache.get(CacheKey::ApiSession) == previous);
                }
                "rotate" => {
                    assert!(matches!(result, Outcome::Success { .. }), "{result:?}");
                    assert!(cache.get(CacheKey::Certificate).is_some());
                    assert!(
                        last == Identity::load_or_generate(&*cache)
                            .unwrap()
                            .public_pem()
                            .unwrap()
                    );
                }
                "conflict" => assert!(
                    matches!(
                        result,
                        Outcome::Failed {
                            retryable: false,
                            ..
                        }
                    ),
                    "{result:?}"
                ),
                "expired" => {
                    assert_eq!(result, Outcome::SessionNeeded);
                    assert!(cache.get(CacheKey::ApiSession).is_none());
                }
                _ => assert_eq!(result, Outcome::Cancelled),
            }
        }
    }

    struct Shared(Arc<MemoryCache>);
    impl PersistentCache for Shared {
        fn get(&self, k: CacheKey) -> Option<Vec<u8>> {
            self.0.get(k)
        }
        fn put(&self, k: CacheKey, v: Vec<u8>) {
            self.0.put(k, v)
        }
        fn remove(&self, k: CacheKey) {
            self.0.remove(k)
        }
        fn clear_all(&self) {
            self.0.clear_all()
        }
    }

    #[test]
    fn queued_refresh_rechecks_the_committed_cache_and_clock() {
        let root = tempfile::tempdir().unwrap();
        let manager = manager(root.path(), true);
        let scope = manager.scope("account".into());
        let cache = Arc::new(MemoryCache::default());
        let lock = scope.write_slot().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|threads| {
            let handle = threads.spawn(|| {
                tx.send(()).unwrap();
                manager.execute(
                    "account".into(),
                    Box::new(Shared(cache.clone())),
                    Job::Scheduled,
                )
            });
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
            cache.put(CacheKey::Certificate, material::encode_certificate(&cert()));
            drop(lock);
            assert_eq!(
                handle.join().unwrap(),
                Outcome::NotDue {
                    next_attempt_at: 300
                }
            );
        });
        for invalidate in [false, true] {
            cache.put(CacheKey::Certificate, material::encode_certificate(&cert()));
            let res = manager.force_refresh(
                "account".into(),
                Box::new(Shared(cache.clone())),
                invalidate,
            );
            assert_eq!(res, Outcome::SessionNeeded);
            assert_eq!(cache.get(CacheKey::Certificate).is_none(), invalidate);
        }
    }

    #[test]
    fn lock_errors_postpone_jobs_without_preventing_connections() {
        use crate::api::coordination::{CoordinationBackend, Lease};
        struct Broken;
        impl CoordinationBackend for Broken {
            fn try_lock(&self, name: &str) -> std::io::Result<Option<Lease>> {
                if name.ends_with(".writer") {
                    Ok(Some(Box::new(std::fs::File::open(
                        std::env::current_exe()?
                    )?)))
                } else {
                    Err(std::io::ErrorKind::PermissionDenied.into())
                }
            }
        }
        let root = tempfile::tempdir().unwrap();
        let mut m = manager(root.path(), true);
        m.locks = Coordinator::with_backend(Arc::new(Broken));
        assert!(
            m.scope("a".into())
                .enter_connection(&false.into())
                .is_none()
        );
        assert!(matches!(
            m.run_scheduled("a".into(), Box::new(MemoryCache::default())),
            Outcome::Failed {
                retryable: true,
                next_attempt_at: Some(1900),
                ..
            }
        ));
    }
}
