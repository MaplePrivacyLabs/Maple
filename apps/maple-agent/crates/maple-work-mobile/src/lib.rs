//! Single-account foreground client. The UI gets a bounded set of states.
//! Only the worker thread owns the SDK client and its credentials.

mod discovery;

pub use discovery::Computer;
use std::{
    num::NonZeroU16,
    time::{Duration, Instant},
};

use maple_sdk::{ClientApp, OpenSecretClient, Pcr0Environment};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue {
    Configuration,
    Required,
    Credentials,
    Unavailable,
    RateLimited,
    Identity,
    LocalSignOut,
    Expired,
    VerifyEmail,
    Plan,
    EligibilityUnavailable,
    InvalidListing,
}

#[derive(Clone, Copy)]
pub struct LocalProfile {
    port: NonZeroU16,
    project: Uuid,
}

impl LocalProfile {
    /// Accept only the exact Local form. Reconstruct the URL from the port
    /// before passing it to the SDK, with no fallback to a hosted origin.
    pub fn new(origin: &str, project: &str) -> Result<Self, Issue> {
        let port = origin
            .strip_prefix("http://127.0.0.1:")
            .and_then(|v| v.parse::<NonZeroU16>().ok())
            .ok_or(Issue::Configuration)?;
        let project = Uuid::parse_str(project).map_err(|_| Issue::Configuration)?;
        let profile = Self { port, project };
        if project.is_nil() || profile.origin() != origin {
            return Err(Issue::Configuration);
        }
        Ok(profile)
    }

    pub fn origin(self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn client(self) -> Result<OpenSecretClient, Issue> {
        OpenSecretClient::new_with_pcr0_environment(self.origin(), Pcr0Environment::Development)
            .map(|client| client.with_client_app(ClientApp::Work))
            .map_err(|_| Issue::Configuration)
    }
}

pub struct Credentials {
    email: String,
    password: Zeroizing<String>,
}

impl Credentials {
    pub fn new(email: String, password: String) -> Result<Self, Issue> {
        let password = Zeroizing::new(password);
        let email = email.trim().to_ascii_lowercase();
        if email.is_empty() || password.is_empty() {
            return Err(Issue::Required);
        }
        Ok(Self { email, password })
    }
}

/// Display data for the authenticated account, never the submitted form.
#[derive(Clone)]
pub struct AccountInfo {
    pub email: Option<String>,
    pub verified: bool,
}

pub enum Request {
    SignIn(Credentials),
    Discover,
    SignOut,
}

pub enum Reply {
    SignedIn(AccountInfo),
    Computers(Result<Vec<Computer>, Issue>),
    SignedOut(Option<Issue>),
}

type Job = (Request, oneshot::Sender<Reply>);

/// Serialize requests on one runtime, independent of GPUI's main thread.
/// Dropping the reply receiver cancels a pending login. Sign-out always
/// drains, even if the caller has closed its screen.
pub struct Account(mpsc::Sender<Job>);

impl Account {
    pub fn start(profile: LocalProfile) -> Result<Self, Issue> {
        let (sender, mut jobs) = mpsc::channel::<Job>(2);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Issue::Unavailable)?;
        std::thread::Builder::new()
            .name("work-account".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let mut session: Option<Session> = None;
                    while let Some((request, mut reply)) = jobs.recv().await {
                        match request {
                            Request::SignIn(credentials) => {
                                if let Some(current) = &session {
                                    // Switching users requires an explicit sign-out.
                                    let _ = reply.send(Reply::SignedIn(current.info.clone()));
                                    continue;
                                }
                                let result = tokio::select! {
                                    biased;
                                    _ = reply.closed() => continue,
                                    result = sign_in(profile, credentials) => result,
                                };
                                match result {
                                    Ok(current) => {
                                        if reply.send(Reply::SignedIn(current.info.clone())).is_ok()
                                        {
                                            session = Some(current);
                                        } else {
                                            revoke(current.client).await;
                                        }
                                    }
                                    Err(issue) => {
                                        let _ = reply.send(Reply::SignedOut(Some(issue)));
                                    }
                                }
                            }
                            Request::Discover => {
                                let Some(current) = &mut session else {
                                    let _ = reply.send(Reply::SignedOut(Some(Issue::Expired)));
                                    continue;
                                };
                                let result = tokio::select! {
                                    biased;
                                    _ = reply.closed() => continue,
                                    result = current.discover() => result,
                                };
                                if matches!(result, Err(Issue::Expired)) {
                                    let _ = current.client.clear_tokens().await;
                                    session = None;
                                    let _ = reply.send(Reply::SignedOut(Some(Issue::Expired)));
                                } else {
                                    let _ = reply.send(Reply::Computers(result));
                                }
                            }
                            Request::SignOut => {
                                let problem = match session.take() {
                                    Some(current) => revoke(current.client).await,
                                    None => None,
                                };
                                let _ = reply.send(Reply::SignedOut(problem));
                            }
                        }
                    }
                })
            })
            .map_err(|_| Issue::Unavailable)?;
        Ok(Self(sender))
    }

    pub fn request(&self, request: Request) -> oneshot::Receiver<Reply> {
        let (send, receive) = oneshot::channel();
        // At most one active operation and its cancelling sign-out can coexist.
        // A stopped worker drops the sender and the UI fails closed.
        let _ = self.0.try_send((request, send));
        receive
    }
}

struct Session {
    client: OpenSecretClient,
    info: AccountInfo,
    retry_after: Option<Instant>,
}

async fn revoke(client: OpenSecretClient) -> Option<Issue> {
    let revoked = matches!(
        timeout(Duration::from_secs(5), client.logout()).await,
        Ok(Ok(()))
    );
    let _ = client.clear_tokens().await;
    (!revoked).then_some(Issue::LocalSignOut)
}

fn login_failure(error: maple_sdk::Error) -> Issue {
    match error.api_status() {
        Some(400 | 401 | 403 | 422) => Issue::Credentials,
        Some(429) => Issue::RateLimited,
        _ => Issue::Unavailable,
    }
}

fn verify_account(expected: Uuid, actual: Uuid) -> Result<(), Issue> {
    if expected.is_nil() || expected != actual {
        return Err(Issue::Identity);
    }
    Ok(())
}

async fn sign_in(profile: LocalProfile, mut credentials: Credentials) -> Result<Session, Issue> {
    let client = profile.client()?;
    let result = timeout(Duration::from_secs(30), async {
        let password = std::mem::take(&mut *credentials.password);
        let expected = client
            .login(credentials.email, password, profile.project)
            .await
            .map_err(login_failure)?
            .id;
        let user = client
            .get_user()
            .await
            .map_err(|_| Issue::Unavailable)?
            .user;
        verify_account(expected, user.id)?;
        Ok(AccountInfo {
            email: user.email,
            verified: user.email_verified,
        })
    })
    .await
    .unwrap_or(Err(Issue::Unavailable));
    match result {
        Ok(info) => Ok(Session {
            client,
            info,
            retry_after: None,
        }),
        Err(issue) => {
            if client.get_tokens().ok().flatten().is_some() {
                let _ = revoke(client).await;
            }
            Err(issue)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "37b273ac-fd24-4dfb-8f93-9d91acc77234";

    #[test]
    fn local_origin_is_an_exact_round_trip() {
        let origin = "http://127.0.0.1:31313";
        assert_eq!(LocalProfile::new(origin, PROJECT).unwrap().origin(), origin);
        for invalid in [
            "",
            "https://example.invalid",
            "http://localhost:3000",
            "http://0.0.0.0:3000",
            "http://127.0.0.1",
            "http://127.0.0.1:0",
            "http://127.0.0.1:65536",
            "http://127.0.0.1:01",
            "http://127.0.0.1:+3000",
            "http://127.0.0.1:80/",
            "http://127.0.0.1:80@other",
            "http://127.0.0.1:80?x",
            "http://127.0.0.1:80#x",
        ] {
            assert!(LocalProfile::new(invalid, PROJECT).is_err());
        }
        for invalid in ["", "wrong", &Uuid::nil().to_string()] {
            assert!(LocalProfile::new(origin, invalid).is_err());
        }
    }

    #[test]
    fn normalize_the_email_only() {
        let c = Credentials::new(" Example@EXAMPLE.invalid ".into(), "  abc  ".into()).unwrap();
        assert_eq!(c.email, "example@example.invalid");
        assert_eq!(&*c.password, "  abc  ");
        assert!(Credentials::new(" ".into(), "pw".into()).is_err());
        assert!(Credentials::new("a".into(), String::new()).is_err());
    }

    #[test]
    fn an_account_must_match_the_authenticated_profile() {
        let id = Uuid::from_u128(42);
        assert!(verify_account(id, id).is_ok());
        assert_eq!(
            verify_account(id, Uuid::from_u128(43)),
            Err(Issue::Identity)
        );
        assert_eq!(
            verify_account(Uuid::nil(), Uuid::nil()),
            Err(Issue::Identity)
        );
    }

    #[test]
    fn sign_in_errors_are_closed_categories() {
        let failure = |status| {
            login_failure(maple_sdk::Error::Api {
                status,
                message: "private response body".into(),
            })
        };
        assert_eq!(failure(401), Issue::Credentials);
        assert_eq!(failure(429), Issue::RateLimited);
        assert_eq!(failure(503), Issue::Unavailable);
    }
}
