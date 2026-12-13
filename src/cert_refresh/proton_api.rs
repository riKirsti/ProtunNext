// Copyright (c) 2026 Proton AG
//
// This file is part of ProtonVPN.
//
// ProtonVPN is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// ProtonVPN is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with ProtonVPN.  If not, see <https://www.gnu.org/licenses/>.

//! The real [`CertificateApi`]: the Proton API, through muon and rcrl, on the host's network.

use crate::api::{
    account::refresh_settings,
    account_material::{self as material, CookiesStore, Store},
    host::{Executor, Host},
};
use futures::FutureExt as _;
use futures::future::LocalBoxFuture;
use muon::common::AuthErr;
use muon::{App, Context, Environment};
use proton_vpn_rcrl::error::RetriedError;
use proton_vpn_rcrl::types::{CertificateRefreshSettings, Ed25519PublicKey};
use proton_vpn_rcrl::{Certificate, RefreshError, Urgency};
use std::error::Error as _;
use std::sync::Arc;

use super::{CertificateApi, FetchFailure, REQUEST_BUDGET, SessionFailure, internal_error};
use crate::api::cert_refresh::CertificateRefreshConfig;
use crate::api::connection::{CacheKey, ForkSelectorInfo, PersistentCache};
use crate::api::events::{ApiEndpoint, ErrorEvent};
fn api_error(endpoint: ApiEndpoint, error: &muon::Error) -> ErrorEvent {
    let http_code = error.http_code().map(|code| code.as_u16());
    let proton_code = error.proton_error_code();
    ErrorEvent::ApiError {
        endpoint,
        http_code,
        proton_code,
        message: error.proton_error_reason(),
        refresh_token_invalid: http_code == Some(422) && proton_code == Some(10013),
    }
}

/// Sends each certificate request with `session`, the given key and urgency.
type FetchWithSession = Box<
    dyn Fn(Ed25519PublicKey, Urgency) -> LocalBoxFuture<'static, Result<Certificate, RefreshError>>,
>;

pub(crate) struct ProtonApi {
    app: Result<App, String>,
    env: Result<Environment, String>,
    settings: CertificateRefreshSettings,
    cache: Arc<dyn PersistentCache>,
    fetch: Option<FetchWithSession>,
}

impl ProtonApi {
    pub(crate) fn new(config: &CertificateRefreshConfig, cache: Arc<dyn PersistentCache>) -> Self {
        let app = App::new(config.app_version.clone())
            .map(|app| app.with_user_agent(config.user_agent.clone()))
            .map_err(|e| format!("invalid app version: {e:?}"));
        let env = material::environment(&config.muon_env).map_err(|e| e.to_string());
        let settings = refresh_settings(config.certificate_duration);
        Self {
            app,
            env,
            settings,
            cache,
            fetch: None,
        }
    }

    /// A muon client over the host's network. Whatever session it opens or refreshes is stored in
    /// the cache straight away, so it survives the work being cancelled.
    fn client(
        &self,
        cookies: CookiesStore,
    ) -> Result<muon::Client<impl Context<SessionKey = ()> + use<>>, SessionFailure> {
        let invalid = |message: &String| SessionFailure::failed(message.clone(), false);
        let app = self.app.clone().map_err(|m| invalid(&m))?;
        let env = self.env.clone().map_err(|m| invalid(&m))?;
        let store = Store(self.cache.clone());
        muon::Client::builder(app, env)
            .with_operating_system(Host::default(), rand::rng())
            .with_local_executor(Executor)
            .with_persistence(store)
            .with_cookie_store(cookies)
            .register_sdk(proton_vpn_rcrl::sdk())
            .build()
            .map_err(|e| {
                SessionFailure::failed(format!("failed to build the muon client: {e:?}"), false)
            })
    }

    /// Makes `session` the one certificates are fetched with.
    fn use_session<C: Context<SessionKey = ()> + 'static>(&mut self, session: muon::Session<C>) {
        let settings = self.settings.clone();
        self.fetch = Some(Box::new(move |key, urgency| {
            let (session, settings) = (session.clone(), settings.clone());
            async move {
                proton_vpn_rcrl::fetch_certificate(Some(session), key, settings, urgency)
                    .await
                    .result
            }
            .boxed_local()
        }));
    }
}

impl CertificateApi for ProtonApi {
    async fn open_session(
        &mut self,
        fork_selector: Option<ForkSelectorInfo>,
    ) -> Result<(), SessionFailure> {
        match fork_selector {
            Some(ForkSelectorInfo { selector, cookies }) => {
                let jar = CookiesStore::default();
                *jar.0.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(zeroize::Zeroizing::new(cookies));
                let client = self.client(jar)?;
                let login = async {
                    let session = client.new_session_without_credentials(()).await?;
                    match session.auth().from_fork().with_selector(&selector).await {
                        muon::auth::WithSelectorFlow::Ok(session, _) => Ok(session),
                        muon::auth::WithSelectorFlow::Failed { reason, .. } => {
                            Err(muon::Error::from(reason))
                        }
                    }
                };
                let session = login.await.map_err(|e| {
                    if was_fork_rejected(&e) {
                        SessionFailure::Needed
                    } else {
                        SessionFailure::Failed {
                            error: api_error(ApiEndpoint::Auth, &e),
                            retryable: true,
                        }
                    }
                })?;
                self.use_session(session);
            }
            None => {
                if self.cache.get(CacheKey::ApiSession).is_none() {
                    return Err(SessionFailure::Needed);
                }
                let client = self.client(CookiesStore::default())?;
                let session = client.get_session(()).await.ok_or(SessionFailure::Needed)?;
                self.use_session(session);
            }
        }
        Ok(())
    }

    async fn fetch(&mut self, key: &Ed25519PublicKey) -> Result<Certificate, FetchFailure> {
        let urgency = Urgency::urgent().capped(REQUEST_BUDGET);
        let Some(fetch) = self.fetch.as_ref() else {
            let error = internal_error("no session to fetch the certificate with".to_string());
            return Err(FetchFailure::Failed {
                error,
                retryable: false,
                http_retry_after: None,
            });
        };
        let result = fetch(key.clone(), urgency).await;
        result.map_err(|error| match error {
            RefreshError::KeyRejected(_) => FetchFailure::KeyRejected,
            RefreshError::SessionRejected(_) => FetchFailure::SessionRejected,
            RefreshError::Retried(ref retried) => FetchFailure::Failed {
                error: retried_error_event(retried),
                retryable: true,
                http_retry_after: retried.retry_after(),
            },
            other => FetchFailure::Failed {
                error: internal_error(other.to_string()),
                retryable: false,
                http_retry_after: None,
            },
        })
    }
}

fn retried_error_event(error: &RetriedError) -> ErrorEvent {
    match error {
        RetriedError::Transport(e)
        | RetriedError::TokenRefresh(e)
        | RetriedError::RequestBuilding(e) => api_error(ApiEndpoint::CertificateRefresh, e),
        RetriedError::Reply(reply) => {
            let info = reply.0.error_info();
            ErrorEvent::ApiError {
                endpoint: ApiEndpoint::CertificateRefresh,
                http_code: Some(info.http_code.into()),
                proton_code: info.maybe_body_error.as_ref().map(|body| body.code),
                message: info.maybe_body_error.map(|body| body.error),
                refresh_token_invalid: false,
            }
        }
        other => internal_error(other.to_string()),
    }
}

/// Returns true if the fork failed because it was rejected, in which case
/// a new fork selector can help. Processes the error like rcrl does.
fn was_fork_rejected(error: &muon::Error) -> bool {
    match error.http_code().map(|code| code.as_u16()) {
        Some(408 | 409 | 429 | 500..=599) => false,
        Some(_) => true,
        None => error.source().is_some_and(|source| source.is::<AuthErr>()),
    }
}
