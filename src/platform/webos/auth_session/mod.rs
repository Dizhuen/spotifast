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
mod tests;
