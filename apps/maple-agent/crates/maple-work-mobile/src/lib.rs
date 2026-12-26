//! Single-account foreground client. The UI gets a bounded set of states.
//! Only the worker thread owns the SDK client and its credentials.

uniffi::setup_scaffolding!();

pub mod application;
mod auth;
pub use auth::{BrowserSignIn, SignInProvider, browser_sign_in};
mod discovery;
pub mod remote;
mod services;
pub use maple_work_remote::{client::Change, tasks};
pub type Feed = mpsc::Receiver<Change>;
mod storage;

use storage::{Rotation, Storage};

pub use discovery::Computer;
use std::{
    num::NonZeroU16,
    sync::Arc,
    time::{Duration, Instant},
};

use maple_sdk::{ClientApp, OpenSecretClient, Pcr0Environment};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Issue {
    Configuration,
    Required,
    Credentials,
    NewPassword,
    PasswordMismatch,
    Registration,
    Browser,
    Unavailable,
    RateLimited,
    Identity,
    LocalSignOut,
    Expired,
    VerifyEmail,
    Plan,
    EligibilityUnavailable,
    InvalidListing,
    Remote(remote::Problem),
    Locked,
    Storage,
    ClearFailed,
    SaveFailed,
}

#[derive(Clone, Copy)]
pub struct Profile {
    route: Route,
    project: Uuid,
}

/// Each build selects exactly one profile. Neither discovery metadata
/// nor a runtime environment variable can change an account's deployment.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Loopback(NonZeroU16),
    // A simulator paired to a source build and a packaged phone use the
    // same Dev services but have different registration and grant scopes.
    DevRelay,
    Dev,
}
#[used]
#[cfg_attr(target_os = "ios", unsafe(link_section = "__TEXT,__maple_info"))]
#[cfg_attr(target_os = "android", unsafe(link_section = ".maple_info"))]
static MOBILE_BUILD: [u8; include_bytes!(concat!(env!("OUT_DIR"), "/work-mobile.json")).len()] =
    *include_bytes!(concat!(env!("OUT_DIR"), "/work-mobile.json"));

const DEV_API: &str = "https://enclave.secretgpt.ai";
const DEV_RELAY: &str = "https://relay-dev.maple.ai/";

impl Route {
    fn deployment(self) -> &'static str {
        match self {
            Self::Loopback(_) => "local",
            Self::DevRelay | Self::Dev => "dev",
        }
    }

    fn channel(self) -> &'static str {
        match self {
            Self::Loopback(_) | Self::DevRelay => "unpackaged",
            Self::Dev => "dev",
        }
    }

    fn uses_dev_relay(self) -> bool {
        matches!(self, Self::DevRelay | Self::Dev)
    }

    fn allowed_relay(self, s: &str) -> bool {
        self.uses_dev_relay() && (s == DEV_RELAY || s == "https://relay-dev.maple.ai./")
    }
}

impl Profile {
    /// Use the desktop project's fixed Dev configuration, without IP fallback.
    fn hosted_dev(route: Route) -> Result<Self, Issue> {
        if !route.uses_dev_relay() {
            return Err(Issue::Configuration);
        }
        #[derive(serde::Deserialize)]
        struct Dev {
            bundle_id: String,
            relay: String,
            api_url: String,
            client_id: Uuid,
            pcr_environment: String,
        }
        let dev: Dev = serde_json::from_slice(&MOBILE_BUILD).map_err(|_| Issue::Configuration)?;
        if dev.bundle_id != "cloud.opensecret.maple.agent.dev"
            || dev.relay != DEV_RELAY
            || dev.api_url != DEV_API
            || dev.pcr_environment != "development"
            || dev.client_id.is_nil()
        {
            return Err(Issue::Configuration);
        }
        Ok(Self {
            route,
            project: dev.client_id,
        })
    }

    fn auth_origin(self) -> Result<String, Issue> {
        if !self.route.uses_dev_relay() {
            return Err(Issue::Configuration);
        }
        #[derive(serde::Deserialize)]
        struct Broker {
            auth_origin: String,
        }
        let broker: Broker =
            serde_json::from_slice(&MOBILE_BUILD).map_err(|_| Issue::Configuration)?;
        if broker.auth_origin != "https://auth-dev.maple.ai" {
            return Err(Issue::Configuration);
        }
        Ok(broker.auth_origin)
    }

    pub fn is_dev_relay(self) -> bool {
        self.route.uses_dev_relay()
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    fn keychain_scope(self) -> String {
        match self.route {
            Route::Loopback(port) => format!("local/unpackaged/{}/{port}", self.project),
            Route::DevRelay | Route::Dev => {
                format!("dev/{}/{}", self.route.channel(), self.project)
            }
        }
    }

    /// Accept only the exact Local form. Reconstruct the URL from the port
    /// before passing it to the SDK, with no fallback to a hosted origin.
    pub fn local(origin: &str, project: &str) -> Result<Self, Issue> {
        let port = origin
            .strip_prefix("http://127.0.0.1:")
            .and_then(|v| v.parse::<NonZeroU16>().ok())
            .ok_or(Issue::Configuration)?;
        let project = Uuid::parse_str(project).map_err(|_| Issue::Configuration)?;
        let profile = Self {
            route: Route::Loopback(port),
            project,
        };
        if project.is_nil() || profile.origin() != origin {
            return Err(Issue::Configuration);
        }
        Ok(profile)
    }

    pub fn origin(self) -> String {
        match self.route {
            Route::Loopback(port) => format!("http://127.0.0.1:{port}"),
            Route::DevRelay | Route::Dev => DEV_API.into(),
        }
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
    register: bool,
}

impl Credentials {
    pub fn new(email: String, password: String) -> Result<Self, Issue> {
        let password = Zeroizing::new(password);
        let email = email.trim().to_ascii_lowercase();
        if email.is_empty() || password.is_empty() {
            return Err(Issue::Required);
        }
        Ok(Self {
            email,
            password,
            register: false,
        })
    }

    fn register(email: String, password: String, confirmation: String) -> Result<Self, Issue> {
        let confirmation = Zeroizing::new(confirmation);
        let mut form = Self::new(email, password)?;
        if !(8..=64).contains(&form.password.chars().count()) {
            return Err(Issue::NewPassword);
        }
        if form.password != confirmation {
            return Err(Issue::PasswordMismatch);
        }
        form.register = true;
        Ok(form)
    }
}

/// Display data for the authenticated account, never the submitted form.
#[derive(Clone)]
pub struct AccountInfo {
    id: Uuid,
    services: Option<Arc<services::AccountServices>>,
    pub email: Option<String>,
    pub verified: bool,
}

pub enum Request {
    Suspend,
    Restore,
    SignIn(Credentials),
    Browser(auth::BrowserAttempt),
    Discover,
    #[cfg(any(target_os = "ios", test))]
    PairedComputers,
    Remote(remote::Action),
    SignOut,
}

pub enum Reply {
    Blocked(Issue),
    SignedIn(AccountInfo),
    Computers(Result<remote::Directory, Issue>),
    Remote(Result<Box<remote::Update>, Issue>),
    SignedOut(Option<Issue>),
}

type Job = (Request, oneshot::Sender<Reply>);

/// Serialize requests on one runtime, independent of the main UI thread.
/// Dropping the reply receiver cancels a pending login. Sign-out always
/// drains, even if the caller has closed its screen.
pub struct Account(mpsc::Sender<Job>);

impl Account {
    async fn run(profile: Profile, mut jobs: mpsc::Receiver<Job>) {
        let mut worker = Worker {
            profile,
            storage: None,
            session: None,
            clear_pending: false,
        };
        while let Some((request, mut reply)) = jobs.recv().await {
            if matches!(request, Request::Suspend) {
                // Close the subscription and old rotation writer. A resume
                // must recheck the Keychain and the verified account.
                if let Some(mut session) = worker.session.take() {
                    session.worker.stop().await;
                    session.disconnect().await;
                    session.rotation.close();
                    let _ = session.client.clear_on_tokens_updated();
                }
                let _ = reply.send(Reply::SignedOut(None));
                continue;
            }
            if matches!(request, Request::SignOut) {
                let _ = reply.send(worker.sign_out(None).await);
                continue;
            }
            if reply.is_closed() {
                continue;
            }
            let fresh = matches!(request, Request::SignIn(_) | Request::Browser(_))
                && worker.session.is_none();
            let result = worker.handle(request, &mut reply).await;
            if matches!(reply.send(result), Err(Reply::SignedIn(_))) && fresh {
                // Cancellation won the race after the Keychain write.
                worker.sign_out(None).await;
            }
        }
    }

    pub fn request(
        &self,
        request: Request,
    ) -> impl Future<Output = Result<Reply, oneshot::error::RecvError>> + use<> {
        let jobs = self.0.clone();
        async move {
            let (send, receive) = oneshot::channel();
            // Wait for capacity so a queued sign-out is always delivered.
            // A stopped worker drops the sender and the UI fails closed.
            let _ = jobs.send((request, send)).await;
            receive.await
        }
    }
}

struct Worker {
    profile: Profile,
    storage: Option<Storage>,
    session: Option<Session>,
    // An unlock or foreground callback must never turn a failed deletion
    // into an automatic login. Only a successful sign-out clears this.
    clear_pending: bool,
}

impl Worker {
    fn storage(&mut self) -> Result<Storage, Issue> {
        if let Some(storage) = &self.storage {
            return Ok(storage.clone());
        }
        let storage = Storage::open(self.profile)?;
        self.storage = Some(storage.clone());
        Ok(storage)
    }

    async fn handle(&mut self, request: Request, reply: &mut oneshot::Sender<Reply>) -> Reply {
        if self.clear_pending {
            return Reply::Blocked(Issue::ClearFailed);
        }
        let storage = match self.storage() {
            Ok(storage) => storage,
            Err(issue) => return Reply::Blocked(issue),
        };
        if let Some(current) = &mut self.session {
            let response = match request {
                #[cfg(any(target_os = "ios", test))]
                Request::PairedComputers => {
                    let listing = tokio::select! {
                        biased;
                        _ = reply.closed() => return Reply::Blocked(Issue::Unavailable),
                        result = current.paired_computers(&storage) => result,
                    };
                    Reply::Computers(listing)
                }
                Request::Discover => {
                    let listing = tokio::select! {
                        biased;
                        _ = reply.closed() => return Reply::Blocked(Issue::Unavailable),
                        result = current.directory(&storage) => result,
                    };
                    if listing.is_err() {
                        current.disconnect().await;
                    }
                    Reply::Computers(listing)
                }
                Request::Remote(action) => {
                    // A dropped UI response cancels networking. Any pending
                    // pairing confirmation or send ID has already been saved.
                    let update = tokio::select! {
                        biased;
                        _ = reply.closed() => {
                            current.disconnect().await;
                            return Reply::Blocked(Issue::Unavailable)
                        }
                        response = current.perform(&storage, action) => response,
                    };
                    Reply::Remote(update.map(Box::new))
                }
                #[cfg(any(target_os = "ios", test))]
                Request::Restore => {
                    if let Err(issue) = current.rotation.check() {
                        return self.sign_out(Some(issue)).await;
                    }
                    if current
                        .info
                        .services
                        .as_ref()
                        .is_none_or(|s| s.phone_lease().is_none())
                    {
                        return self.sign_out(Some(Issue::Expired)).await;
                    }
                    Reply::SignedIn(current.info.clone())
                }
                // Switching users requires an explicit sign-out.
                _ => return Reply::SignedIn(current.info.clone()),
            };
            if let Err(issue) = current.rotation.check() {
                return self.sign_out(Some(issue)).await;
            }
            if matches!(
                response,
                Reply::Computers(Err(Issue::Expired)) | Reply::Remote(Err(Issue::Expired))
            ) || current.client.get_tokens().is_ok_and(|pair| pair.is_none())
            {
                return self.sign_out(Some(Issue::Expired)).await;
            }
            return response;
        }
        let restoring = matches!(request, Request::Restore);
        let result = match request {
            Request::SignIn(credentials) => {
                sign_in(self.profile, credentials, &storage, reply).await
            }
            Request::Browser(attempt) => {
                match auth::sign_in(self.profile, attempt, &storage, reply).await {
                    Ok(Some(session)) => Ok(session),
                    Ok(None) => return Reply::SignedOut(None),
                    Err(issue) => Err(issue),
                }
            }
            Request::Restore => match storage.load() {
                Ok(Some((id, client))) => tokio::select! {
                    biased;
                    _ = reply.closed() => return Reply::Blocked(Issue::Unavailable),
                    result = restore(client, id, &storage) => result,
                },
                Ok(None) => return Reply::SignedOut(None),
                Err(issue) => Err(issue),
            },
            _ => return Reply::SignedOut(Some(Issue::Expired)),
        };
        match result {
            Ok(current) => {
                let info = current.info.clone();
                self.session = Some(current);
                Reply::SignedIn(info)
            }
            Err(issue @ (Issue::Identity | Issue::Expired | Issue::SaveFailed)) => {
                // Never reuse a rejected, mismatched, or incompletely rotated pair.
                if let Err(error) = storage.forget() {
                    return Reply::Blocked(error);
                }
                Reply::SignedOut(Some(issue))
            }
            Err(issue @ (Issue::Locked | Issue::Storage)) => Reply::Blocked(issue),
            Err(issue) if restoring => Reply::Blocked(issue),
            Err(issue) => Reply::SignedOut(Some(issue)),
        }
    }

    async fn sign_out(&mut self, reason: Option<Issue>) -> Reply {
        self.clear_pending = true;
        let Ok(storage) = self.storage() else {
            return Reply::Blocked(Issue::ClearFailed);
        };
        let client = if let Some(mut current) = self.session.take() {
            current.worker.stop().await;
            current.disconnect().await;
            current.rotation.close();
            let _ = current.client.clear_on_tokens_updated();
            Ok(Some(current.client))
        } else {
            // An offline restore may still have an account to sign out.
            storage
                .load()
                .map(|saved| saved.map(|(_, client)| Arc::new(client)))
        };
        let deleted = storage.forget();
        let warning = match client {
            Ok(Some(client)) => revoke(&client).await,
            Ok(None) => None,
            Err(_) => Some(Issue::LocalSignOut),
        };
        match deleted {
            Err(error) => Reply::Blocked(error),
            Ok(()) => {
                self.clear_pending = false;
                Reply::SignedOut(reason.or(warning))
            }
        }
    }
}

struct Session {
    id: Uuid,
    remote: Option<remote::Controller>,
    client: Arc<OpenSecretClient>,
    worker: services::Worker,
    info: AccountInfo,
    retry_after: Option<Instant>,
    rotation: Arc<Rotation>,
}

async fn revoke(client: &OpenSecretClient) -> Option<Issue> {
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

async fn sign_in(
    profile: Profile,
    mut credentials: Credentials,
    storage: &Storage,
    reply: &mut oneshot::Sender<Reply>,
) -> Result<Session, Issue> {
    let client = profile.client()?;
    let password = std::mem::take(&mut *credentials.password);
    // Once sent, await the bounded login even if cancelled. The server
    // may already have issued a session we need to revoke.
    let id = timeout(Duration::from_secs(20), async {
        if credentials.register {
            client
                .register(credentials.email, password, profile.project, None)
                .await
        } else {
            client
                .login(credentials.email, password, profile.project)
                .await
        }
    })
    .await
    .map_err(|_| Issue::Unavailable)?
    .map_err(|error| {
        if credentials.register && matches!(error.api_status(), Some(400 | 401 | 403 | 409 | 422)) {
            Issue::Registration
        } else {
            login_failure(error)
        }
    })?
    .id;
    finish_sign_in(client, id, storage, reply).await
}

async fn finish_sign_in(
    client: OpenSecretClient,
    id: Uuid,
    storage: &Storage,
    reply: &mut oneshot::Sender<Reply>,
) -> Result<Session, Issue> {
    let validate = async {
        let info = verify(&client, id).await?;
        let rotation = Rotation::attach(storage, id, &client)?;
        storage.save(id, &client)?;
        Ok((info, rotation))
    };
    let (info, rotation) = finish_login(reply, validate, revoke(&client)).await?;
    Ok(Session::verified(client, info, rotation))
}

async fn finish_login<T>(
    reply: &mut oneshot::Sender<Reply>,
    validate: impl Future<Output = Result<T, Issue>>,
    revoke: impl Future<Output = Option<Issue>>,
) -> Result<T, Issue> {
    let result = tokio::select! {
        biased;
        _ = reply.closed() => Err(Issue::Unavailable),
        result = validate => result,
    };
    if result.is_err() {
        revoke.await;
    }
    result
}

async fn restore(client: OpenSecretClient, id: Uuid, storage: &Storage) -> Result<Session, Issue> {
    // A restored access token can need rotation on the very first request.
    let rotation = Rotation::attach(storage, id, &client)?;
    let info = verify(&client, id).await;
    if let Err(issue) = rotation.check() {
        rotation.close();
        let _ = client.clear_on_tokens_updated();
        revoke(&client).await;
        return Err(issue);
    }
    Ok(Session::verified(client, info?, rotation))
}

async fn verify(client: &OpenSecretClient, expected: Uuid) -> Result<AccountInfo, Issue> {
    let user = timeout(Duration::from_secs(15), client.get_user())
        .await
        .map_err(|_| Issue::Unavailable)?
        .map_err(|error| match error.api_status() {
            Some(401 | 403) => Issue::Expired,
            Some(429) => Issue::RateLimited,
            _ if client.get_tokens().is_ok_and(|p| p.is_none()) => Issue::Expired,
            _ => Issue::Unavailable,
        })?
        .user;
    verify_account(expected, user.id)?;
    Ok(AccountInfo {
        id: expected,
        services: None,
        email: user.email,
        verified: user.email_verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "37b273ac-fd24-4dfb-8f93-9d91acc77234";

    #[test]
    fn local_origin_is_an_exact_round_trip() {
        let origin = "http://127.0.0.1:31313";
        assert_eq!(Profile::local(origin, PROJECT).unwrap().origin(), origin);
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
            assert!(Profile::local(invalid, PROJECT).is_err());
        }
        for invalid in ["", "wrong", &Uuid::nil().to_string()] {
            assert!(Profile::local(origin, invalid).is_err());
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

    #[tokio::test]
    async fn cancelling_during_verification_revokes_the_fresh_session() {
        let (mut reply, receive) = oneshot::channel();
        let (started, waiting) = oneshot::channel();
        let mut saved = false;
        let mut revoked = false;
        let validating = async {
            started.send(()).unwrap();
            std::future::pending::<()>().await;
            saved = true;
            Ok(())
        };
        let cancel = async {
            waiting.await.unwrap();
            drop(receive);
        };
        let cleanup = async {
            revoked = true;
            None
        };
        let (result, ()) = tokio::join!(finish_login(&mut reply, validating, cleanup), cancel);
        assert!(result.is_err());
        assert!(revoked);
        assert!(!saved);
    }

    #[tokio::test]
    async fn a_queued_sign_out_waits_for_capacity() {
        let (jobs, mut receiver) = mpsc::channel(1);
        let account = Account(jobs);
        let (tx, _rx) = oneshot::channel();
        assert!(account.0.try_send((Request::Restore, tx)).is_ok());
        let queue = async {
            let (Request::Restore, _) = receiver.recv().await.unwrap() else {
                panic!()
            };
            let (Request::SignOut, tx) = receiver.recv().await.unwrap() else {
                panic!()
            };
            assert!(tx.send(Reply::SignedOut(None)).is_ok());
        };
        let (result, ()) = tokio::join!(biased; account.request(Request::SignOut), queue);
        assert!(matches!(result, Ok(Reply::SignedOut(None))));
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
