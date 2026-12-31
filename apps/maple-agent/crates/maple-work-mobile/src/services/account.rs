//! Account operations go to the signed-in Maple SDK, never a paired host.
//! Only the account worker sees session IDs or the rotated token pair.
use super::AccountServices;
use maple_sdk::{LoginMethod, SessionSummary};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, uniffi::Record)]
pub struct AccountProfile {
    pub name: Option<String>,
    pub email: Option<String>,
    pub verified: bool,
    pub joined: i64,
    pub method: AccountLogin,
    pub password: bool,
}

#[derive(Clone, Copy, uniffi::Enum)]
pub enum AccountLogin {
    Email,
    Guest,
    Github,
    Google,
    Apple,
}

#[derive(Clone, uniffi::Record)]
pub struct DeviceSession {
    pub key: String,
    pub current: bool,
    pub active: bool,
    pub managed: bool,
    pub name: Option<String>,
    pub client: Option<String>,
    pub signed_in: i64,
    pub refreshed: i64,
    pub expires: i64,
    pub revoked: Option<i64>,
}

fn key(account: Uuid, id: Uuid) -> String {
    let mut hash = Sha256::new();
    hash.update(account.as_bytes());
    hash.update(id.as_bytes());
    format!("{:x}", hash.finalize())
}

fn active(session: &SessionSummary) -> bool {
    session.is_active && session.revoked_at.is_none()
}

fn visible(account: Uuid, sessions: Vec<SessionSummary>) -> Vec<DeviceSession> {
    let mut rows = sessions
        .into_iter()
        .map(|s| DeviceSession {
            key: key(account, s.session_id),
            current: s.is_current,
            active: active(&s),
            managed: s.category == "managed_work_host",
            name: s.device_name,
            client: s.client_app,
            signed_in: s.approved_at,
            refreshed: s.last_refreshed_at,
            expires: s
                .absolute_expires_at
                .map_or(s.inactivity_expires_at, |t| t.min(s.inactivity_expires_at)),
            revoked: s.revoked_at,
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|d| (!d.current, !d.active, std::cmp::Reverse(d.refreshed)));
    rows
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum AccountResult {
    Done,
    Invalid,
    CurrentPassword,
    Verify,
    Changed,
    RateLimited,
    Unavailable,
    Unconfirmed,
}

fn outcome(error: maple_sdk::Error) -> AccountResult {
    match error.api_status() {
        Some(429) => AccountResult::RateLimited,
        Some(400 | 422) => AccountResult::Invalid,
        Some(401 | 403) => AccountResult::Verify,
        Some(404 | 409) => AccountResult::Changed,
        _ => AccountResult::Unconfirmed,
    }
}

fn allowed_password(current: &str, next: &str, confirm: &str) -> bool {
    !current.is_empty() && next.chars().count() >= 8 && next == confirm && next != current
}

#[uniffi::export]
impl AccountServices {
    pub async fn profile(&self) -> Option<AccountProfile> {
        let account = self.user;
        let profile = self
            .run(20, move |client| async move {
                let user = client.get_user().await.ok()?.user;
                (user.id == account).then(|| AccountProfile {
                    name: user.name,
                    email: user.email,
                    verified: user.email_verified,
                    joined: user.created_at.timestamp(),
                    method: match user.login_method {
                        LoginMethod::Email => AccountLogin::Email,
                        LoginMethod::Guest => AccountLogin::Guest,
                        LoginMethod::Github => AccountLogin::Github,
                        LoginMethod::Google => AccountLogin::Google,
                        LoginMethod::Apple => AccountLogin::Apple,
                    },
                    password: matches!(user.login_method, LoginMethod::Email | LoginMethod::Guest),
                })
            })
            .await
            .flatten();
        if let Some(info) = &profile {
            self.verified
                .store(info.verified, std::sync::atomic::Ordering::Relaxed);
        }
        profile
    }

    pub async fn sessions(&self) -> Option<Vec<DeviceSession>> {
        let account = self.user;
        self.run(20, move |client| async move {
            client
                .list_sessions()
                .await
                .ok()
                .map(|r| visible(account, r.sessions))
        })
        .await
        .flatten()
    }

    pub async fn sign_out_device(&self, device: String, confirmed: bool) -> AccountResult {
        if !confirmed {
            return AccountResult::Invalid;
        }
        let account = self.user;
        self.run(35, move |client| async move {
            let Ok(list) = client.list_sessions().await else {
                return AccountResult::Unavailable;
            };
            let Some(selected) = list.sessions.iter().find(|row| {
                active(row) && !row.is_current && key(account, row.session_id) == device
            }) else {
                return AccountResult::Changed;
            };
            match client.revoke_session(selected.session_id).await {
                Ok(reply) if reply.session_id == selected.session_id => AccountResult::Done,
                Ok(_) => AccountResult::Unconfirmed,
                Err(error) => outcome(error),
            }
        })
        .await
        .unwrap_or(AccountResult::Unconfirmed)
    }

    pub async fn sign_out_other_devices(
        &self,
        include_managed: bool,
        confirmed: bool,
    ) -> AccountResult {
        if !confirmed {
            return AccountResult::Invalid;
        }
        self.run(25, move |client| async move {
            match client.revoke_other_sessions(include_managed).await {
                Ok(_) => AccountResult::Done,
                Err(error) => outcome(error),
            }
        })
        .await
        .unwrap_or(AccountResult::Unconfirmed)
    }

    pub async fn update_password(
        &self,
        current: String,
        new_password: String,
        confirmation: String,
    ) -> AccountResult {
        let mut current = Zeroizing::new(current);
        let mut new_password = Zeroizing::new(new_password);
        let confirmation = Zeroizing::new(confirmation);
        if !allowed_password(&current, &new_password, &confirmation) {
            return AccountResult::Invalid;
        }
        drop(confirmation);
        let user = self.user;
        self.run(45, move |client| async move {
            let Ok(response) = client.get_user().await else {
                return AccountResult::Verify;
            };
            if response.user.id != user
                || !matches!(
                    response.user.login_method,
                    LoginMethod::Email | LoginMethod::Guest
                )
            {
                return AccountResult::Invalid;
            }
            match client
                .change_password(
                    std::mem::take(&mut *current),
                    std::mem::take(&mut *new_password),
                )
                .await
            {
                Ok(()) => AccountResult::Done,
                Err(error) if error.api_status() == Some(401) => AccountResult::CurrentPassword,
                Err(error) => outcome(error),
            }
        })
        .await
        .unwrap_or(AccountResult::Unconfirmed)
    }

    pub async fn send_verification(&self) -> AccountResult {
        let Some(info) = self.profile().await else {
            return AccountResult::Unavailable;
        };
        if info.verified || info.email.is_none() {
            return AccountResult::Changed;
        }
        self.run(20, |client| async move {
            match client.request_new_verification_code().await {
                Ok(()) => AccountResult::Done,
                Err(error) => outcome(error),
            }
        })
        .await
        .unwrap_or(AccountResult::Unconfirmed)
    }

    pub async fn verify_email(&self, code: String) -> AccountResult {
        let code = Zeroizing::new(code);
        if code.trim().is_empty() || code.len() > 256 {
            return AccountResult::Invalid;
        }
        let result = self
            .run(20, move |client| async move {
                match client.verify_email(code.trim().to_owned()).await {
                    Ok(()) => AccountResult::Done,
                    Err(error) => outcome(error),
                }
            })
            .await
            .unwrap_or(AccountResult::Unconfirmed);
        if result == AccountResult::Done {
            self.verified
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_view_distinguishes_current_ended_and_managed_sessions() {
        let account = Uuid::new_v4();
        let row = |id: u128, current: bool, managed: bool, revoked: Option<i64>| SessionSummary {
            session_id: Uuid::from_u128(id),
            category: if managed { "managed_work_host" } else { "user" }.into(),
            is_current: current,
            is_active: true,
            client_app: None,
            device_name: None,
            host_public_key: None,
            approved_at: 1,
            last_refreshed_at: 100,
            inactivity_expires_at: 1000,
            absolute_expires_at: Some(800),
            revoked_at: revoked,
            revocation_reason: None,
        };
        let list = visible(
            account,
            vec![
                row(1, false, false, Some(500)),
                row(2, false, true, None),
                row(3, true, false, None),
            ],
        );
        assert_eq!(list.len(), 3);
        assert!(list[0].current);
        assert!(list[1].managed && list[1].active);
        assert_eq!(list[1].expires, 800);
        assert!(!list[2].active);
        assert_eq!(list[2].revoked, Some(500));
    }

    #[test]
    fn account_controls_have_device_scoped_handles_and_desktop_password_rules() {
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let session = Uuid::new_v4();
        assert_ne!(key(first, session), key(second, session));
        assert_ne!(key(first, session), session.to_string());
        assert!(!allowed_password("current", "short", "short"));
        assert!(!allowed_password("current1", "current1", "current1"));
        assert!(!allowed_password("current", "different", "mismatch"));
        assert!(allowed_password("current", "new choice", "new choice"));
    }
}
