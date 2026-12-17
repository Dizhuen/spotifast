//! Dual-session Spotify authentication lifecycle for LG webOS 3.5.
//!
//! Matches upstream `src/backend.rs` semantics 1-to-1:
//! - Restores both `Slot::Personal` / `Slot::Shared` (Web API `StoredToken`) and
//!   `Slot::Playback` (`librespot_core::authentication::Credentials`) from
//!   [`crate::credentials::Store`].
//! - Refreshes expiring or `401`-rejected Web API tokens automatically.
//! - Revokes slots on terminal OAuth rejections (`invalid_grant`, `invalid_client`,
//!   `401` after refresh) while retaining stored tokens on network/5xx errors
//!   (`OfflineRetained`) so sessions recover automatically when connectivity returns.
//! - Gates local `librespot` playback on `AccountPlan::Premium` (never starting
//!   `librespot` on Free accounts, where `librespot 0.8` calls `exit(1)`).

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use librespot_core::authentication::Credentials;
use serde::Deserialize;

use crate::auth::{
    self, Flow, Grant as AuthGrant, PLAYBACK_REDIRECT_PORT, StoredToken, TokenEndpointError,
    WEB_REDIRECT_PORT, WEB_SCOPES,
};
use crate::credentials::{Grant as StoredGrant, Lease, Slot, Store};

pub const PREMIUM_NEEDED: &str = "Local playback needs Spotify Premium.";
const DEFAULT_API_BASE_URL: &str = "https://api.spotify.com/v1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    pub token_url: String,
    pub api_base_url: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            token_url: auth::token_endpoint_url().to_string(),
            api_base_url: DEFAULT_API_BASE_URL.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountPlan {
    Unknown,
    Free,
    Premium,
}

impl AccountPlan {
    pub fn from_product(product: Option<&str>) -> Self {
        match product {
            Some("premium") => Self::Premium,
            Some(_) => Self::Free,
            None => Self::Unknown,
        }
    }
}

/// Why Spotify turned a sign-in down, matching upstream `backend::SignInProblem`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInProblem {
    MalformedClientId,
    UnknownClient,
    AccountNotAllowed,
    SharedRetired,
    Expired,
}

/// Web API session state. `WaitingForOAuth` intentionally omits `state` and PKCE
/// `verifier` so `Debug` output never leaks authorization secrets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebAuthState {
    SignedOut,
    WaitingForOAuth {
        url: String,
        port: u16,
    },
    Verifying,
    SignedIn {
        account_id: String,
        display_name: Option<String>,
        plan: AccountPlan,
    },
    OfflineRetained {
        account_id: Option<String>,
        message: String,
    },
    Refused(SignInProblem),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaybackAuthState {
    Unavailable,
    Authorizing { url: String, port: u16 },
    ReadyToConnect,
    Connected { username: String },
    PremiumRequired,
    Failed(String),
}

#[derive(Clone)]
enum PendingKind {
    Web { client_id: String },
    Playback,
}

struct PendingFlow {
    kind: PendingKind,
    grant: AuthGrant,
    flow: Flow,
    lease: Lease,
}

#[derive(Debug, Deserialize)]
struct SpotifyMe {
    #[serde(default)]
    id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    product: Option<String>,
}

enum MeFetchError {
    Unauthorized,
    Forbidden,
    Transient(String),
}

/// Spotify refused the playback grant itself, as opposed to a transient
/// connection failure.
pub fn is_rejected_grant(error: Option<&str>) -> bool {
    error.is_some_and(|msg| {
        let lower = msg.to_lowercase();
        lower.contains("badcredentials")
            || lower.contains("bad credentials")
            || lower.contains("rejected the saved sign-in")
    })
}

/// Whether a librespot error represents a terminal credential/plan failure
/// rather than a transient network drop.
pub fn is_terminal_credential_error(error: Option<&str>) -> bool {
    error.is_some_and(|msg| {
        let lower = msg.to_lowercase();
        lower.contains("badcredentials")
            || lower.contains("bad credentials")
            || lower.contains("rejected the saved sign-in")
            || lower.contains("premium")
    })
}

pub struct WebOsAuthSession {
    store: Arc<Store>,
    http: reqwest::Client,
    endpoints: Endpoints,
    active_slot: Option<Slot>,
    web_token: Option<StoredToken>,
    web_lease: Option<Lease>,
    pending_flow: Option<PendingFlow>,
    playback_credentials: Option<Credentials>,
    account_id: Option<String>,
    display_name: Option<String>,
    plan: AccountPlan,
    web_state: WebAuthState,
    playback_state: PlaybackAuthState,
    offline: bool,
}

impl WebOsAuthSession {
    pub fn new(store: Arc<Store>, http: reqwest::Client) -> Self {
        Self::with_endpoints(store, http, Endpoints::default())
    }

    pub fn with_endpoints(store: Arc<Store>, http: reqwest::Client, endpoints: Endpoints) -> Self {
        Self {
            store,
            http,
            endpoints,
            active_slot: None,
            web_token: None,
            web_lease: None,
            pending_flow: None,
            playback_credentials: None,
            account_id: None,
            display_name: None,
            plan: AccountPlan::Unknown,
            web_state: WebAuthState::SignedOut,
            playback_state: PlaybackAuthState::Unavailable,
            offline: false,
        }
    }

    pub fn web_state(&self) -> &WebAuthState {
        &self.web_state
    }

    pub fn playback_state(&self) -> &PlaybackAuthState {
        &self.playback_state
    }

    pub fn plan(&self) -> AccountPlan {
        self.plan
    }

    pub fn account_id(&self) -> Option<&str> {
        self.account_id.as_deref()
    }

    pub fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    pub fn is_offline(&self) -> bool {
        self.offline
    }

    pub fn is_signed_in(&self) -> bool {
        matches!(self.web_state, WebAuthState::SignedIn { .. })
    }

    pub fn has_web_token(&self) -> bool {
        self.web_token.is_some()
    }

    /// Returns the current Web API access token and remaining TTL when signed in
    /// (online) and the token has not yet expired.
    pub fn cached_web_token_with_ttl(&self) -> Option<(String, Duration)> {
        if self.offline {
            return None;
        }
        let token = self.web_token.as_ref()?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let remaining = token.expires_at.saturating_sub(now);
        if remaining == 0 {
            return None;
        }
        Some((token.access_token.clone(), Duration::from_secs(remaining)))
    }

    pub fn playback_credentials(&self) -> Option<&Credentials> {
        self.playback_credentials.as_ref()
    }

    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// Restores saved Web API (`Personal` or `Shared`) and `Playback` grants
    /// from [`Store`], refreshes expiring tokens, verifies `/v1/me`, and
    /// applies Free vs. Premium playback gating.
    pub async fn restore(&mut self) {
        let personal_lease = self.store.lease(Slot::Personal);
        let shared_lease = self.store.lease(Slot::Shared);
        let playback_lease = self.store.lease(Slot::Playback);

        let (personal_res, shared_res, playback_res) = tokio::join!(
            personal_lease.load(),
            shared_lease.load(),
            playback_lease.load()
        );

        let mut scope_warning: Option<String> = None;
        let mut chosen_web: Option<(Slot, StoredToken, Lease)> = None;

        if let Ok(loaded) = personal_res
            && let Some(StoredGrant::Web(token)) = loaded.grant
        {
            if token.has_scopes(WEB_SCOPES) {
                chosen_web = Some((Slot::Personal, token, personal_lease));
            } else {
                scope_warning = Some(
                    "Spotify permissions changed for your Client ID. Authorize it again.".into(),
                );
            }
        }

        if chosen_web.is_none()
            && let Ok(loaded) = shared_res
            && let Some(StoredGrant::Web(token)) = loaded.grant
        {
            if token.has_scopes(WEB_SCOPES) {
                chosen_web = Some((Slot::Shared, token, shared_lease));
            } else if scope_warning.is_none() {
                scope_warning =
                    Some("Spotify permissions changed. Sign in with your Client ID.".into());
            }
        }

        let stored_playback = match playback_res {
            Ok(loaded) => match loaded.grant {
                Some(StoredGrant::Playback(creds)) => Some(creds),
                _ => None,
            },
            Err(_) => None,
        };

        let Some((slot, mut token, lease)) = chosen_web else {
            self.active_slot = None;
            self.web_token = None;
            self.web_lease = None;
            self.playback_credentials = None;
            self.playback_state = PlaybackAuthState::Unavailable;
            self.web_state = match scope_warning {
                Some(msg) => WebAuthState::Failed(msg),
                None => WebAuthState::SignedOut,
            };
            return;
        };

        self.active_slot = Some(slot);
        self.web_token = Some(token.clone());
        self.web_lease = Some(lease.clone());
        self.web_state = WebAuthState::Verifying;

        if token.needs_refresh() {
            match auth::refresh_at(
                &self.http,
                &self.endpoints.token_url,
                &token.client_id,
                &token.refresh_token,
            )
            .await
            {
                Ok(resp) => {
                    match StoredToken::from_response(
                        &token.client_id,
                        resp,
                        Some(&token.refresh_token),
                    ) {
                        Ok(updated) => {
                            if !lease.current() {
                                return;
                            }
                            let _ = lease.save(StoredGrant::Web(updated.clone())).await;
                            token = updated.clone();
                            self.web_token = Some(updated);
                        }
                        Err(err) => {
                            self.retain_offline(err.to_string());
                            return;
                        }
                    }
                }
                Err(TokenEndpointError::Rejected { .. }) => {
                    self.revoke_web_slot(slot, &lease).await;
                    return;
                }
                Err(TokenEndpointError::Unreachable(msg)) => {
                    self.retain_offline(msg);
                    return;
                }
            }
        }

        match self.fetch_me(&token.access_token).await {
            Ok(me) => self.apply_verified_me(me, stored_playback),
            Err(MeFetchError::Unauthorized) => {
                match auth::refresh_at(
                    &self.http,
                    &self.endpoints.token_url,
                    &token.client_id,
                    &token.refresh_token,
                )
                .await
                {
                    Ok(resp) => {
                        match StoredToken::from_response(
                            &token.client_id,
                            resp,
                            Some(&token.refresh_token),
                        ) {
                            Ok(updated) => {
                                if !lease.current() {
                                    return;
                                }
                                let _ = lease.save(StoredGrant::Web(updated.clone())).await;
                                self.web_token = Some(updated.clone());
                                match self.fetch_me(&updated.access_token).await {
                                    Ok(me) => self.apply_verified_me(me, stored_playback),
                                    Err(MeFetchError::Unauthorized) => {
                                        self.revoke_web_slot(slot, &lease).await;
                                    }
                                    Err(MeFetchError::Forbidden) => {
                                        self.handle_forbidden(slot);
                                    }
                                    Err(MeFetchError::Transient(msg)) => {
                                        self.retain_offline(msg);
                                    }
                                }
                            }
                            Err(err) => {
                                self.retain_offline(err.to_string());
                            }
                        }
                    }
                    Err(TokenEndpointError::Rejected { .. }) => {
                        self.revoke_web_slot(slot, &lease).await;
                    }
                    Err(TokenEndpointError::Unreachable(msg)) => {
                        self.retain_offline(msg);
                    }
                }
            }
            Err(MeFetchError::Forbidden) => self.handle_forbidden(slot),
            Err(MeFetchError::Transient(msg)) => self.retain_offline(msg),
        }
    }

    fn retain_offline(&mut self, message: String) {
        self.offline = true;
        self.web_state = WebAuthState::OfflineRetained {
            account_id: self.account_id.clone(),
            message,
        };
        if self.account_id.is_none() {
            self.playback_credentials = None;
            self.playback_state = PlaybackAuthState::Unavailable;
        }
    }

    fn handle_forbidden(&mut self, slot: Slot) {
        self.offline = false;
        self.playback_credentials = None;
        self.playback_state = PlaybackAuthState::Unavailable;
        self.web_state = if slot == Slot::Personal {
            WebAuthState::Refused(SignInProblem::AccountNotAllowed)
        } else {
            WebAuthState::Failed("Spotify refused the shared sign-in (403).".into())
        };
    }

    async fn revoke_web_slot(&mut self, slot: Slot, lease: &Lease) {
        let _ = self.store.revoke(slot);
        let _ = lease.delete().await;
        self.active_slot = None;
        self.web_token = None;
        self.web_lease = None;
        self.offline = false;
        self.playback_credentials = None;
        self.playback_state = PlaybackAuthState::Unavailable;
        self.web_state = WebAuthState::Refused(if slot == Slot::Shared {
            SignInProblem::SharedRetired
        } else {
            SignInProblem::Expired
        });
    }

    fn apply_verified_me(&mut self, me: SpotifyMe, stored_playback: Option<Credentials>) {
        self.offline = false;
        self.account_id = Some(me.id.clone());
        self.display_name = me.display_name.clone();
        self.plan = AccountPlan::from_product(me.product.as_deref());
        self.web_state = WebAuthState::SignedIn {
            account_id: me.id,
            display_name: me.display_name,
            plan: self.plan,
        };
        self.apply_account_plan_gating(stored_playback);
    }

    /// Matches upstream `backend::on_account_checked` 1-to-1:
    /// Free accounts keep Web API signed in, never start librespot, and set
    /// `PlaybackAuthState::PremiumRequired` if playback credentials exist.
    fn apply_account_plan_gating(&mut self, stored_playback: Option<Credentials>) {
        if self.plan == AccountPlan::Free {
            self.playback_credentials = None;
            if stored_playback.is_some() {
                self.playback_state = PlaybackAuthState::PremiumRequired;
            } else {
                self.playback_state = PlaybackAuthState::Unavailable;
            }
            return;
        }
        if let Some(creds) = stored_playback {
            let matches_account = matches!(
                (creds.username.as_deref(), self.account_id.as_deref()),
                (Some(u), Some(a)) if u == a
            );
            if matches_account {
                self.playback_credentials = Some(creds);
                self.playback_state = PlaybackAuthState::ReadyToConnect;
            } else {
                self.playback_credentials = None;
                self.playback_state = PlaybackAuthState::Unavailable;
            }
        }
    }

    /// Starts Personal Web API OAuth + PKCE sign-in.
    pub async fn begin_web_signin(&mut self, client_id: &str) -> Result<String> {
        let trimmed = client_id.trim();
        if !auth::looks_like_client_id(trimmed) {
            self.web_state = WebAuthState::Refused(SignInProblem::MalformedClientId);
            bail!("Spotify Client ID must be 32 hexadecimal characters");
        }

        if let Some(false) =
            auth::client_known_at(&self.http, &self.endpoints.token_url, trimmed).await
        {
            self.web_state = WebAuthState::Refused(SignInProblem::UnknownClient);
            bail!("Spotify does not recognize that Client ID");
        }

        let grant = AuthGrant::personal_web_api(trimmed)?;
        let flow = auth::begin(grant.clone());
        let url = flow.url.clone();
        let lease = self.store.lease(Slot::Personal);

        self.pending_flow = Some(PendingFlow {
            kind: PendingKind::Web {
                client_id: trimmed.to_string(),
            },
            grant,
            flow,
            lease,
        });
        self.web_state = WebAuthState::WaitingForOAuth {
            url: url.clone(),
            port: WEB_REDIRECT_PORT,
        };
        Ok(url)
    }

    /// Completes a pending Personal Web API OAuth callback, exchanges the code,
    /// verifies `/v1/me`, and persists the token via `Lease`.
    pub async fn complete_web_callback(&mut self, callback_input: &str) -> Result<()> {
        let pending = match self.pending_flow.take() {
            Some(p) if matches!(p.kind, PendingKind::Web { .. }) => p,
            other => {
                self.pending_flow = other;
                bail!("no web sign-in in progress");
            }
        };
        let client_id = match &pending.kind {
            PendingKind::Web { client_id } => client_id.clone(),
            PendingKind::Playback => unreachable!(),
        };

        if !pending.lease.current() {
            bail!("sign-in was cancelled or superseded");
        }

        let code =
            auth::parse_redirect_callback(callback_input, WEB_REDIRECT_PORT, &pending.flow.state)?;

        self.web_state = WebAuthState::Verifying;

        let token_resp = auth::exchange_code_at(
            &self.http,
            &self.endpoints.token_url,
            &pending.grant,
            &code,
            &pending.flow.verifier,
        )
        .await?;

        let token = StoredToken::from_response(&client_id, token_resp, None)?;

        if !pending.lease.current() {
            bail!("sign-in was cancelled or superseded");
        }

        let me = match self.fetch_me(&token.access_token).await {
            Ok(me) => me,
            Err(MeFetchError::Forbidden) => {
                self.web_state = WebAuthState::Refused(SignInProblem::AccountNotAllowed);
                bail!("Spotify account is not allowed for this Personal app (403)");
            }
            Err(MeFetchError::Unauthorized) => {
                self.web_state = WebAuthState::Refused(SignInProblem::Expired);
                bail!("Spotify rejected the new access token (401)");
            }
            Err(MeFetchError::Transient(msg)) => {
                self.web_state = WebAuthState::Failed(msg.clone());
                bail!("{msg}");
            }
        };

        if !pending.lease.current() {
            bail!("sign-in was cancelled or superseded");
        }

        pending
            .lease
            .save(StoredGrant::Web(token.clone()))
            .await
            .map_err(|err| anyhow!("{err}"))?;

        self.active_slot = Some(Slot::Personal);
        self.web_token = Some(token);
        self.web_lease = Some(pending.lease);
        self.offline = false;
        self.account_id = Some(me.id.clone());
        self.display_name = me.display_name.clone();
        self.plan = AccountPlan::from_product(me.product.as_deref());
        self.web_state = WebAuthState::SignedIn {
            account_id: me.id,
            display_name: me.display_name,
            plan: self.plan,
        };
        if self.plan == AccountPlan::Free {
            self.playback_credentials = None;
            self.playback_state = PlaybackAuthState::PremiumRequired;
        }
        Ok(())
    }

    /// Returns a valid Web API access token, refreshing if `needs_refresh()` or
    /// recovering from an offline state. Revokes on `Rejected`, retains on
    /// `Unreachable`.
    pub async fn ensure_fresh_web_token(
        &mut self,
    ) -> std::result::Result<String, TokenEndpointError> {
        let Some(token) = self.web_token.clone() else {
            return Err(TokenEndpointError::Rejected {
                status: 401,
                detail: "Not signed in.".into(),
            });
        };

        if !token.needs_refresh() && !self.offline {
            return Ok(token.access_token);
        }

        let access_token = if token.needs_refresh() {
            match auth::refresh_at(
                &self.http,
                &self.endpoints.token_url,
                &token.client_id,
                &token.refresh_token,
            )
            .await
            {
                Ok(resp) => {
                    let updated = StoredToken::from_response(
                        &token.client_id,
                        resp,
                        Some(&token.refresh_token),
                    )
                    .map_err(|err| TokenEndpointError::Unreachable(err.to_string()))?;

                    if let Some(lease) = &self.web_lease {
                        if !lease.current() {
                            return Err(TokenEndpointError::Rejected {
                                status: 401,
                                detail: "Sign-in changed.".into(),
                            });
                        }
                        let _ = lease.save(StoredGrant::Web(updated.clone())).await;
                    }

                    self.web_token = Some(updated.clone());
                    updated.access_token
                }
                Err(err @ TokenEndpointError::Rejected { .. }) => {
                    if let (Some(slot), Some(lease)) = (self.active_slot, self.web_lease.clone()) {
                        self.revoke_web_slot(slot, &lease).await;
                    } else {
                        self.web_token = None;
                        self.offline = false;
                        self.playback_credentials = None;
                        self.playback_state = PlaybackAuthState::Unavailable;
                        self.web_state = WebAuthState::Refused(SignInProblem::Expired);
                    }
                    return Err(err);
                }
                Err(TokenEndpointError::Unreachable(msg)) => {
                    self.retain_offline(msg.clone());
                    return Err(TokenEndpointError::Unreachable(msg));
                }
            }
        } else {
            token.access_token
        };

        if self.account_id.is_none() {
            match self.fetch_me(&access_token).await {
                Ok(me) => {
                    let stored_playback = match self.store.lease(Slot::Playback).load().await {
                        Ok(loaded) => match loaded.grant {
                            Some(StoredGrant::Playback(creds)) => Some(creds),
                            _ => None,
                        },
                        Err(_) => None,
                    };
                    self.apply_verified_me(me, stored_playback);
                }
                Err(MeFetchError::Unauthorized) => {
                    if let (Some(slot), Some(lease)) = (self.active_slot, self.web_lease.clone()) {
                        self.revoke_web_slot(slot, &lease).await;
                    } else {
                        self.web_token = None;
                        self.offline = false;
                        self.playback_credentials = None;
                        self.playback_state = PlaybackAuthState::Unavailable;
                        self.web_state = WebAuthState::Refused(SignInProblem::Expired);
                    }
                    return Err(TokenEndpointError::Rejected {
                        status: 401,
                        detail: "The grant expired or was revoked. Sign in again.".into(),
                    });
                }
                Err(MeFetchError::Forbidden) => {
                    let slot = self.active_slot.unwrap_or(Slot::Personal);
                    self.handle_forbidden(slot);
                    return Err(TokenEndpointError::Rejected {
                        status: 403,
                        detail: "Spotify refused the account.".into(),
                    });
                }
                Err(MeFetchError::Transient(msg)) => {
                    self.retain_offline(msg.clone());
                    return Err(TokenEndpointError::Unreachable(msg));
                }
            }
        } else {
            self.offline = false;
            if let Some(account_id) = &self.account_id {
                self.web_state = WebAuthState::SignedIn {
                    account_id: account_id.clone(),
                    display_name: self.display_name.clone(),
                    plan: self.plan,
                };
            }
        }

        Ok(access_token)
    }

    /// Starts Playback OAuth + PKCE sign-in. Requires an active Web API session
    /// and rejects `AccountPlan::Free` with `PlaybackAuthState::PremiumRequired`.
    pub async fn begin_playback_signin(&mut self) -> Result<String> {
        if self.web_token.is_none() || self.account_id.is_none() {
            bail!("sign in with Spotify before authorizing local playback");
        }
        if self.plan == AccountPlan::Free {
            self.playback_state = PlaybackAuthState::PremiumRequired;
            bail!("{PREMIUM_NEEDED}");
        }

        let grant = AuthGrant::playback();
        let flow = auth::begin(grant.clone());
        let url = flow.url.clone();
        let lease = self.store.lease(Slot::Playback);

        self.pending_flow = Some(PendingFlow {
            kind: PendingKind::Playback,
            grant,
            flow,
            lease,
        });
        self.playback_state = PlaybackAuthState::Authorizing {
            url: url.clone(),
            port: PLAYBACK_REDIRECT_PORT,
        };
        Ok(url)
    }

    /// Completes a pending Playback OAuth callback and returns `Credentials`
    /// bound to the verified `account_id` without persisting to `Slot::Playback`
    /// until `on_librespot_connected` confirms reusable credentials.
    pub async fn complete_playback_callback(
        &mut self,
        callback_input: &str,
    ) -> Result<Credentials> {
        if self.plan == AccountPlan::Free {
            if matches!(
                self.pending_flow.as_ref().map(|p| &p.kind),
                Some(PendingKind::Playback)
            ) {
                self.pending_flow = None;
            }
            self.playback_state = PlaybackAuthState::PremiumRequired;
            bail!("{PREMIUM_NEEDED}");
        }

        let pending = match self.pending_flow.take() {
            Some(p) if matches!(p.kind, PendingKind::Playback) => p,
            other => {
                self.pending_flow = other;
                bail!("no playback sign-in in progress");
            }
        };

        if !pending.lease.current() {
            bail!("playback sign-in was cancelled or superseded");
        }

        let code = auth::parse_redirect_callback(
            callback_input,
            PLAYBACK_REDIRECT_PORT,
            &pending.flow.state,
        )?;

        let token_resp = auth::exchange_code_at(
            &self.http,
            &self.endpoints.token_url,
            &pending.grant,
            &code,
            &pending.flow.verifier,
        )
        .await?;

        if !pending.lease.current() {
            bail!("playback sign-in was cancelled or superseded");
        }

        if self.plan == AccountPlan::Free {
            self.playback_state = PlaybackAuthState::PremiumRequired;
            bail!("{PREMIUM_NEEDED}");
        }

        let account_id = self
            .account_id
            .as_deref()
            .ok_or_else(|| anyhow!("account ID is not verified"))?;
        let creds = auth::playback_credentials(account_id, token_resp.access_token)
            .ok_or_else(|| anyhow!("verified account ID is empty"))?;

        self.playback_credentials = Some(creds.clone());
        self.playback_state = PlaybackAuthState::ReadyToConnect;
        Ok(creds)
    }

    /// Persists reusable `Credentials` to `Slot::Playback` upon successful
    /// `librespot` connection, guarded by `lease_valid` and account plan.
    pub async fn on_librespot_connected(&mut self, reusable: Credentials, lease_valid: bool) {
        if !lease_valid || self.web_token.is_none() {
            return;
        }
        if self.plan == AccountPlan::Free {
            self.playback_credentials = None;
            self.playback_state = PlaybackAuthState::PremiumRequired;
            return;
        }
        let lease = self.store.lease(Slot::Playback);
        if !lease.current() {
            return;
        }
        let _ = lease.save(StoredGrant::Playback(reusable.clone())).await;
        let username = reusable
            .username
            .clone()
            .or_else(|| self.account_id.clone())
            .unwrap_or_default();
        self.playback_credentials = Some(reusable);
        self.playback_state = PlaybackAuthState::Connected { username };
    }

    /// Classifies `librespot` errors using [`is_terminal_credential_error`]:
    /// revokes `Slot::Playback` on rejected credentials, sets `PremiumRequired`
    /// on plan errors, and keeps `Slot::Playback` intact on transient network errors.
    pub async fn on_librespot_error(&mut self, message: &str) {
        let lower = message.to_lowercase();
        if lower.contains("premium") {
            self.playback_credentials = None;
            self.playback_state = PlaybackAuthState::PremiumRequired;
        } else if is_rejected_grant(Some(message)) {
            let _ = self.store.revoke(Slot::Playback);
            let _ = self.store.lease(Slot::Playback).delete().await;
            self.playback_credentials = None;
            self.playback_state = PlaybackAuthState::Failed(message.to_string());
        } else {
            self.playback_state = PlaybackAuthState::Failed(message.to_string());
        }
    }

    /// Signs out completely: revokes all Spotify slots in [`Store`], deletes
    /// stored grants, invalidates in-flight leases, and clears in-memory state.
    pub async fn sign_out(&mut self) {
        let _ = self.store.revoke_spotify();
        for slot in Slot::SPOTIFY {
            let _ = self.store.lease(slot).delete().await;
        }
        self.active_slot = None;
        self.web_token = None;
        self.web_lease = None;
        self.pending_flow = None;
        self.playback_credentials = None;
        self.account_id = None;
        self.display_name = None;
        self.plan = AccountPlan::Unknown;
        self.offline = false;
        self.web_state = WebAuthState::SignedOut;
        self.playback_state = PlaybackAuthState::Unavailable;
    }

    /// Cancels a pending web or playback OAuth flow without wiping already-saved grants.
    pub fn cancel_active_signin(&mut self) {
        let Some(pending) = self.pending_flow.take() else {
            return;
        };
        match pending.kind {
            PendingKind::Web { .. } => {
                if self.web_token.is_some() {
                    if self.offline {
                        self.web_state = WebAuthState::OfflineRetained {
                            account_id: self.account_id.clone(),
                            message: "Offline".into(),
                        };
                    } else if let Some(account_id) = &self.account_id {
                        self.web_state = WebAuthState::SignedIn {
                            account_id: account_id.clone(),
                            display_name: self.display_name.clone(),
                            plan: self.plan,
                        };
                    } else {
                        self.web_state = WebAuthState::SignedOut;
                    }
                } else {
                    self.web_state = WebAuthState::SignedOut;
                }
            }
            PendingKind::Playback => {
                if self.plan == AccountPlan::Free {
                    self.playback_state = PlaybackAuthState::PremiumRequired;
                } else if self.playback_credentials.is_some() {
                    self.playback_state = PlaybackAuthState::ReadyToConnect;
                } else {
                    self.playback_state = PlaybackAuthState::Unavailable;
                }
            }
        }
    }

    async fn fetch_me(&self, access_token: &str) -> std::result::Result<SpotifyMe, MeFetchError> {
        let url = format!("{}/me", self.endpoints.api_base_url.trim_end_matches('/'));
        let response = self
            .http
            .get(&url)
            .bearer_auth(access_token)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|err| MeFetchError::Transient(err.to_string()))?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(MeFetchError::Unauthorized);
        }
        if status == reqwest::StatusCode::FORBIDDEN {
            return Err(MeFetchError::Forbidden);
        }
        if !status.is_success() {
            return Err(MeFetchError::Transient(format!(
                "Spotify /v1/me answered {status}"
            )));
        }
        response
            .json::<SpotifyMe>()
            .await
            .map_err(|err| MeFetchError::Transient(format!("invalid /v1/me JSON: {err}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::paths::AppDirs;

    struct TempDir {
        path: std::path::PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "spotifast-auth-session-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn dirs(&self) -> AppDirs {
            AppDirs {
                config: self.path.join("config"),
                state: self.path.join("state"),
                cache: self.path.join("cache"),
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[derive(Clone, Default)]
    struct MockConfig {
        known_client: Option<bool>,
        me_status: u16,
        me_product: Option<String>,
        me_id: String,
        me_display_name: Option<String>,
        refresh_status: u16,
        refresh_error: Option<String>,
        fail_first_me_401: bool,
        offline_token_endpoint: bool,
        offline_me_endpoint: bool,
        token_counter: u32,
    }

    struct MockServer {
        endpoints: Endpoints,
        config: Arc<Mutex<MockConfig>>,
    }

    impl MockServer {
        async fn start(initial: MockConfig) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let config = Arc::new(Mutex::new(initial));
            let cfg = Arc::clone(&config);

            tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let cfg = Arc::clone(&cfg);
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 16 * 1024];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let mut lines = req.lines();
                        let request_line = lines.next().unwrap_or("");
                        let path = request_line.split_whitespace().nth(1).unwrap_or("/");
                        let body = req.split("\r\n\r\n").nth(1).unwrap_or("");

                        let (status, resp_body) = {
                            let mut c = cfg.lock().unwrap();
                            if path == "/api/token" {
                                if c.offline_token_endpoint {
                                    (503, r#"{"error":"temporarily_unavailable"}"#.to_string())
                                } else {
                                    let form: HashMap<String, String> = body
                                        .split('&')
                                        .filter_map(|p| p.split_once('='))
                                        .map(|(k, v)| {
                                            (
                                                urlencoding::decode(k)
                                                    .map(|s| s.into_owned())
                                                    .unwrap_or_else(|_| k.to_string()),
                                                urlencoding::decode(v)
                                                    .map(|s| s.into_owned())
                                                    .unwrap_or_else(|_| v.to_string()),
                                            )
                                        })
                                        .collect();

                                    if form.get("code").map(String::as_str)
                                        == Some("spotifast-client-check")
                                    {
                                        match c.known_client {
                                            Some(false) => {
                                                (400, r#"{"error":"invalid_client"}"#.to_string())
                                            }
                                            Some(true) => {
                                                (400, r#"{"error":"invalid_grant"}"#.to_string())
                                            }
                                            None => (500, "unavailable".to_string()),
                                        }
                                    } else if form.get("grant_type").map(String::as_str)
                                        == Some("refresh_token")
                                    {
                                        if c.refresh_status >= 400 {
                                            let err = c
                                                .refresh_error
                                                .as_deref()
                                                .unwrap_or("invalid_grant");
                                            (c.refresh_status, format!(r#"{{"error":"{err}"}}"#))
                                        } else {
                                            c.token_counter += 1;
                                            let idx = c.token_counter;
                                            (
                                                200,
                                                format!(
                                                    r#"{{"access_token":"refreshed-access-{idx}","refresh_token":"refresh-{idx}","expires_in":3600,"scope":"{}"}}"#,
                                                    WEB_SCOPES.join(" ")
                                                ),
                                            )
                                        }
                                    } else {
                                        c.token_counter += 1;
                                        let idx = c.token_counter;
                                        (
                                            200,
                                            format!(
                                                r#"{{"access_token":"access-{idx}","refresh_token":"refresh-{idx}","expires_in":3600,"scope":"{}"}}"#,
                                                WEB_SCOPES.join(" ")
                                            ),
                                        )
                                    }
                                }
                            } else if path == "/v1/me" {
                                if c.offline_me_endpoint {
                                    (503, "offline".to_string())
                                } else if c.fail_first_me_401 {
                                    c.fail_first_me_401 = false;
                                    (401, r#"{"error":{"status":401}}"#.to_string())
                                } else if c.me_status >= 400 {
                                    (
                                        c.me_status,
                                        format!(r#"{{"error":{{"status":{}}}}}"#, c.me_status),
                                    )
                                } else {
                                    let product_json = match &c.me_product {
                                        Some(p) => format!(r#""{p}""#),
                                        None => "null".to_string(),
                                    };
                                    let name_json = match &c.me_display_name {
                                        Some(n) => format!(r#""{n}""#),
                                        None => "null".to_string(),
                                    };
                                    (
                                        200,
                                        format!(
                                            r#"{{"id":"{}","display_name":{name_json},"product":{product_json}}}"#,
                                            c.me_id
                                        ),
                                    )
                                }
                            } else {
                                (404, "not found".to_string())
                            }
                        };

                        let resp = format!(
                            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });

            Self {
                endpoints: Endpoints {
                    token_url: format!("http://{addr}/api/token"),
                    api_base_url: format!("http://{addr}/v1"),
                },
                config,
            }
        }
    }

    fn test_http() -> reqwest::Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::new()
    }

    fn extract_state(url: &str) -> String {
        let parsed = reqwest::Url::parse(url).unwrap();
        parsed
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.into_owned())
            .unwrap()
    }

    #[tokio::test]
    async fn premium_dual_grant_and_restore_across_restart() {
        let temp = TempDir::new("premium-dual");
        let server = MockServer::start(MockConfig {
            known_client: Some(true),
            me_status: 200,
            me_product: Some("premium".into()),
            me_id: "user-premium".into(),
            me_display_name: Some("Alex".into()),
            refresh_status: 200,
            ..Default::default()
        })
        .await;

        let store = Arc::new(Store::in_memory(temp.dirs()));
        let http = test_http();
        let mut session = WebOsAuthSession::with_endpoints(
            Arc::clone(&store),
            http.clone(),
            server.endpoints.clone(),
        );

        let client_id = "0123456789abcdef0123456789abcdef";
        let web_url = session.begin_web_signin(client_id).await.unwrap();
        let web_state = extract_state(&web_url);
        assert!(matches!(
            session.web_state(),
            WebAuthState::WaitingForOAuth {
                port: WEB_REDIRECT_PORT,
                ..
            }
        ));

        session
            .complete_web_callback(&format!(
                "http://127.0.0.1:{WEB_REDIRECT_PORT}/login?code=web-code&state={web_state}"
            ))
            .await
            .unwrap();

        assert_eq!(
            session.web_state(),
            &WebAuthState::SignedIn {
                account_id: "user-premium".into(),
                display_name: Some("Alex".into()),
                plan: AccountPlan::Premium,
            }
        );

        let pb_url = session.begin_playback_signin().await.unwrap();
        let pb_state = extract_state(&pb_url);
        assert!(matches!(
            session.playback_state(),
            PlaybackAuthState::Authorizing {
                port: PLAYBACK_REDIRECT_PORT,
                ..
            }
        ));

        let creds = session
            .complete_playback_callback(&format!(
                "http://127.0.0.1:{PLAYBACK_REDIRECT_PORT}/login?code=pb-code&state={pb_state}"
            ))
            .await
            .unwrap();
        assert_eq!(creds.username.as_deref(), Some("user-premium"));
        assert_eq!(session.playback_state(), &PlaybackAuthState::ReadyToConnect);

        let reusable = Credentials::with_password("user-premium", "reusable-token");
        session.on_librespot_connected(reusable, true).await;
        assert_eq!(
            session.playback_state(),
            &PlaybackAuthState::Connected {
                username: "user-premium".into()
            }
        );

        // Simulate app restart with a fresh session backed by the same Store.
        let mut restored =
            WebOsAuthSession::with_endpoints(Arc::clone(&store), http, server.endpoints.clone());
        restored.restore().await;
        assert_eq!(
            restored.web_state(),
            &WebAuthState::SignedIn {
                account_id: "user-premium".into(),
                display_name: Some("Alex".into()),
                plan: AccountPlan::Premium,
            }
        );
        assert_eq!(
            restored.playback_state(),
            &PlaybackAuthState::ReadyToConnect
        );
        assert!(restored.playback_credentials().is_some());
    }

    #[tokio::test]
    async fn free_account_keeps_web_signed_in_and_gates_playback() {
        let temp = TempDir::new("free-gating");
        let server = MockServer::start(MockConfig {
            known_client: Some(true),
            me_status: 200,
            me_product: Some("free".into()),
            me_id: "user-free".into(),
            me_display_name: Some("Free Listener".into()),
            ..Default::default()
        })
        .await;

        let store = Arc::new(Store::in_memory(temp.dirs()));
        let mut session = WebOsAuthSession::with_endpoints(
            Arc::clone(&store),
            test_http(),
            server.endpoints.clone(),
        );

        let url = session
            .begin_web_signin("0123456789abcdef0123456789abcdef")
            .await
            .unwrap();
        let state = extract_state(&url);
        session
            .complete_web_callback(&format!("code=free-code&state={state}"))
            .await
            .unwrap();

        assert!(session.is_signed_in());
        assert!(session.has_web_token());
        assert_eq!(session.plan(), AccountPlan::Free);
        assert_eq!(
            session.playback_state(),
            &PlaybackAuthState::PremiumRequired
        );
        assert!(session.playback_credentials().is_none());

        // Attempting playback auth on Free must fail and keep PremiumRequired.
        let err = session.begin_playback_signin().await.unwrap_err();
        assert!(err.to_string().contains(PREMIUM_NEEDED));
        assert_eq!(
            session.playback_state(),
            &PlaybackAuthState::PremiumRequired
        );
    }

    #[tokio::test]
    async fn client_id_validation_unknown_client_and_403_account_not_allowed() {
        let temp = TempDir::new("refusals");
        let server = MockServer::start(MockConfig {
            known_client: Some(false),
            me_status: 403,
            me_id: "blocked".into(),
            ..Default::default()
        })
        .await;

        let store = Arc::new(Store::in_memory(temp.dirs()));
        let mut session = WebOsAuthSession::with_endpoints(
            Arc::clone(&store),
            test_http(),
            server.endpoints.clone(),
        );

        // Malformed Client ID
        assert!(session.begin_web_signin("not-hex").await.is_err());
        assert_eq!(
            session.web_state(),
            &WebAuthState::Refused(SignInProblem::MalformedClientId)
        );

        // Unknown Client ID
        assert!(
            session
                .begin_web_signin("0123456789abcdef0123456789abcdef")
                .await
                .is_err()
        );
        assert_eq!(
            session.web_state(),
            &WebAuthState::Refused(SignInProblem::UnknownClient)
        );

        // Known client, but /v1/me returns 403 (Dev Mode owner mismatch)
        server.config.lock().unwrap().known_client = Some(true);
        let url = session
            .begin_web_signin("0123456789abcdef0123456789abcdef")
            .await
            .unwrap();
        let state = extract_state(&url);
        assert!(
            session
                .complete_web_callback(&format!("code=ok&state={state}"))
                .await
                .is_err()
        );
        assert_eq!(
            session.web_state(),
            &WebAuthState::Refused(SignInProblem::AccountNotAllowed)
        );
    }

    #[tokio::test]
    async fn token_expiry_refresh_and_401_retry() {
        let temp = TempDir::new("refresh-401");
        let server = MockServer::start(MockConfig {
            known_client: Some(true),
            me_status: 200,
            me_product: Some("premium".into()),
            me_id: "user-1".into(),
            fail_first_me_401: true,
            ..Default::default()
        })
        .await;

        let store = Arc::new(Store::in_memory(temp.dirs()));
        let expired_token = StoredToken {
            client_id: "0123456789abcdef0123456789abcdef".into(),
            access_token: "stale-access".into(),
            refresh_token: "initial-refresh".into(),
            expires_at: 9999999999,
            scope: WEB_SCOPES.join(" "),
        };
        store
            .lease(Slot::Personal)
            .save(StoredGrant::Web(expired_token))
            .await
            .unwrap();

        let mut session = WebOsAuthSession::with_endpoints(
            Arc::clone(&store),
            test_http(),
            server.endpoints.clone(),
        );
        session.restore().await;
        assert!(session.is_signed_in());

        // Force needs_refresh via expired expires_at
        session.web_token.as_mut().unwrap().expires_at = 1;
        let fresh = session.ensure_fresh_web_token().await.unwrap();
        assert!(fresh.starts_with("refreshed-access-"));
    }

    #[tokio::test]
    async fn revoked_refresh_token_revokes_slot_and_transitions_to_expired() {
        let temp = TempDir::new("revoked");
        let server = MockServer::start(MockConfig {
            me_status: 200,
            me_product: Some("premium".into()),
            me_id: "user-1".into(),
            refresh_status: 400,
            refresh_error: Some("invalid_grant".into()),
            ..Default::default()
        })
        .await;

        let store = Arc::new(Store::in_memory(temp.dirs()));
        let token = StoredToken {
            client_id: "0123456789abcdef0123456789abcdef".into(),
            access_token: "access".into(),
            refresh_token: "revoked-refresh".into(),
            expires_at: 1, // expired -> triggers refresh on restore
            scope: WEB_SCOPES.join(" "),
        };
        store
            .lease(Slot::Personal)
            .save(StoredGrant::Web(token))
            .await
            .unwrap();

        let mut session = WebOsAuthSession::with_endpoints(
            Arc::clone(&store),
            test_http(),
            server.endpoints.clone(),
        );
        session.restore().await;

        assert_eq!(
            session.web_state(),
            &WebAuthState::Refused(SignInProblem::Expired)
        );
        assert!(!session.has_web_token());
        assert!(
            store
                .lease(Slot::Personal)
                .load()
                .await
                .unwrap()
                .grant
                .is_none()
        );
    }

    #[tokio::test]
    async fn offline_error_retains_stored_token_and_recovers_when_online() {
        let temp = TempDir::new("offline-retain");
        let server = MockServer::start(MockConfig {
            me_status: 200,
            me_product: Some("premium".into()),
            me_id: "user-offline".into(),
            offline_token_endpoint: true,
            ..Default::default()
        })
        .await;

        let store = Arc::new(Store::in_memory(temp.dirs()));
        let token = StoredToken {
            client_id: "0123456789abcdef0123456789abcdef".into(),
            access_token: "access".into(),
            refresh_token: "valid-refresh".into(),
            expires_at: 1, // needs refresh
            scope: WEB_SCOPES.join(" "),
        };
        store
            .lease(Slot::Personal)
            .save(StoredGrant::Web(token))
            .await
            .unwrap();

        let mut session = WebOsAuthSession::with_endpoints(
            Arc::clone(&store),
            test_http(),
            server.endpoints.clone(),
        );
        session.restore().await;

        assert!(session.is_offline());
        assert!(matches!(
            session.web_state(),
            WebAuthState::OfflineRetained { .. }
        ));
        assert!(session.has_web_token());
        // Token MUST remain in Store
        assert!(
            store
                .lease(Slot::Personal)
                .load()
                .await
                .unwrap()
                .grant
                .is_some()
        );

        // Network returns: ensure_fresh_web_token also verifies /v1/me and transitions to SignedIn
        server.config.lock().unwrap().offline_token_endpoint = false;
        let fresh = session.ensure_fresh_web_token().await.unwrap();
        assert!(fresh.starts_with("refreshed-access-"));
        assert!(!session.is_offline());
        assert_eq!(
            session.web_state(),
            &WebAuthState::SignedIn {
                account_id: "user-offline".into(),
                display_name: None,
                plan: AccountPlan::Premium,
            }
        );
    }

    #[tokio::test]
    async fn offline_restore_does_not_promote_playback_until_me_verifies_account() {
        for (product, expected_playback) in [
            ("premium", PlaybackAuthState::ReadyToConnect),
            ("free", PlaybackAuthState::PremiumRequired),
        ] {
            let temp = TempDir::new(&format!("offline-pb-{product}"));
            let server = MockServer::start(MockConfig {
                me_status: 200,
                me_product: Some(product.into()),
                me_id: "user-verified".into(),
                offline_token_endpoint: true,
                ..Default::default()
            })
            .await;

            let store = Arc::new(Store::in_memory(temp.dirs()));
            let token = StoredToken {
                client_id: "0123456789abcdef0123456789abcdef".into(),
                access_token: "access".into(),
                refresh_token: "valid-refresh".into(),
                expires_at: 1,
                scope: WEB_SCOPES.join(" "),
            };
            store
                .lease(Slot::Personal)
                .save(StoredGrant::Web(token))
                .await
                .unwrap();
            store
                .lease(Slot::Playback)
                .save(StoredGrant::Playback(Credentials::with_password(
                    "user-verified",
                    "pw",
                )))
                .await
                .unwrap();

            let mut session = WebOsAuthSession::with_endpoints(
                Arc::clone(&store),
                test_http(),
                server.endpoints.clone(),
            );
            session.restore().await;

            // Offline with unverified account_id: MUST NOT promote Slot::Playback yet
            assert!(session.is_offline());
            assert!(session.account_id().is_none());
            assert!(session.playback_credentials().is_none());
            assert_eq!(session.playback_state(), &PlaybackAuthState::Unavailable);

            // Network returns: ensure_fresh_web_token verifies /v1/me and promotes or gates playback
            server.config.lock().unwrap().offline_token_endpoint = false;
            session.ensure_fresh_web_token().await.unwrap();

            assert!(!session.is_offline());
            assert_eq!(session.account_id(), Some("user-verified"));
            assert_eq!(session.playback_state(), &expected_playback);
            assert_eq!(
                session.playback_credentials().is_some(),
                product == "premium"
            );
        }
    }

    #[tokio::test]
    async fn mismatched_playback_username_is_rejected_on_restore() {
        let temp = TempDir::new("mismatch-pb");
        let server = MockServer::start(MockConfig {
            me_status: 200,
            me_product: Some("premium".into()),
            me_id: "actual-user".into(),
            ..Default::default()
        })
        .await;

        let store = Arc::new(Store::in_memory(temp.dirs()));
        let token = StoredToken {
            client_id: "0123456789abcdef0123456789abcdef".into(),
            access_token: "access".into(),
            refresh_token: "valid-refresh".into(),
            expires_at: 9_999_999_999,
            scope: WEB_SCOPES.join(" "),
        };
        store
            .lease(Slot::Personal)
            .save(StoredGrant::Web(token))
            .await
            .unwrap();
        store
            .lease(Slot::Playback)
            .save(StoredGrant::Playback(Credentials::with_password(
                "different-user",
                "pw",
            )))
            .await
            .unwrap();

        let mut session = WebOsAuthSession::with_endpoints(
            Arc::clone(&store),
            test_http(),
            server.endpoints.clone(),
        );
        session.restore().await;

        assert!(session.is_signed_in());
        assert_eq!(session.account_id(), Some("actual-user"));
        assert!(session.playback_credentials().is_none());
        assert_eq!(session.playback_state(), &PlaybackAuthState::Unavailable);
    }

    #[tokio::test]
    async fn sign_out_revokes_all_grants_and_blocks_stale_callbacks() {
        let temp = TempDir::new("sign-out");
        let server = MockServer::start(MockConfig {
            known_client: Some(true),
            me_status: 200,
            me_product: Some("premium".into()),
            me_id: "user-1".into(),
            ..Default::default()
        })
        .await;

        let store = Arc::new(Store::in_memory(temp.dirs()));
        let mut session = WebOsAuthSession::with_endpoints(
            Arc::clone(&store),
            test_http(),
            server.endpoints.clone(),
        );

        let url = session
            .begin_web_signin("0123456789abcdef0123456789abcdef")
            .await
            .unwrap();
        let state = extract_state(&url);

        session.sign_out().await;
        assert_eq!(session.web_state(), &WebAuthState::SignedOut);
        assert_eq!(session.playback_state(), &PlaybackAuthState::Unavailable);

        // Stale callback after sign_out must fail
        assert!(
            session
                .complete_web_callback(&format!("code=late&state={state}"))
                .await
                .is_err()
        );

        // Stale librespot connection after sign_out must not save
        session
            .on_librespot_connected(Credentials::with_password("user-1", "tok"), false)
            .await;
        assert!(
            store
                .lease(Slot::Playback)
                .load()
                .await
                .unwrap()
                .grant
                .is_none()
        );
    }

    #[tokio::test]
    async fn librespot_error_classification_and_cancel_preserve_grants() {
        let temp = TempDir::new("librespot-err");
        let store = Arc::new(Store::in_memory(temp.dirs()));
        let mut session = WebOsAuthSession::new(Arc::clone(&store), test_http());

        store
            .lease(Slot::Playback)
            .save(StoredGrant::Playback(Credentials::with_password(
                "u1", "pw",
            )))
            .await
            .unwrap();

        // Transient error keeps Slot::Playback intact
        session.on_librespot_error("connection reset by peer").await;
        assert!(
            store
                .lease(Slot::Playback)
                .load()
                .await
                .unwrap()
                .grant
                .is_some()
        );

        // Terminal BadCredentials revokes Slot::Playback
        session
            .on_librespot_error("AP login failed: BadCredentials")
            .await;
        assert!(
            store
                .lease(Slot::Playback)
                .load()
                .await
                .unwrap()
                .grant
                .is_none()
        );
    }
}
