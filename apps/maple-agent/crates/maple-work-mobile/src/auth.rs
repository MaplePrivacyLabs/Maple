//! The OS browser receives only the SDK's public target and listener state.
//! Authenticated responses never cross the UI boundary. Each form owns one
//! cancellable attempt, including when the browser moves Work offscreen.
use crate::{Issue, Profile, Reply, Session, Storage, finish_sign_in};
use maple_work_auth::{ATTEMPT_TIMEOUT, HandoffListener};
use std::sync::{Arc, Mutex};
use tokio::{sync::oneshot, time::timeout};

#[derive(uniffi::Enum, Clone, Copy)]
pub enum SignInProvider {
    Apple,
    Github,
    Google,
}

impl SignInProvider {
    fn key(self) -> &'static str {
        match self {
            Self::Apple => "apple",
            Self::Github => "github",
            Self::Google => "google",
        }
    }
}

/// One instance per button press. Neither a URL supplied by the caller nor
/// a callback string pasted into the app can substitute for the listener.
#[derive(uniffi::Object)]
pub struct BrowserSignIn {
    attempt: Mutex<Option<BrowserAttempt>>,
    url: Mutex<Option<oneshot::Receiver<String>>>,
    cancel: Mutex<Option<oneshot::Sender<()>>>,
}

pub struct BrowserAttempt {
    locale: String,
    provider: SignInProvider,
    ready: oneshot::Sender<String>,
    cancelled: oneshot::Receiver<()>,
}

#[uniffi::export]
pub fn browser_sign_in(provider: SignInProvider, locale: String) -> Arc<BrowserSignIn> {
    let (ready, url) = oneshot::channel();
    let (cancel, cancelled) = oneshot::channel();
    Arc::new(BrowserSignIn {
        attempt: Mutex::new(Some(BrowserAttempt {
            provider,
            locale,
            ready,
            cancelled,
        })),
        url: Mutex::new(Some(url)),
        cancel: Mutex::new(Some(cancel)),
    })
}

impl BrowserSignIn {
    pub(crate) fn take(&self) -> Result<BrowserAttempt, Issue> {
        self.attempt
            .lock()
            .ok()
            .and_then(|mut item| item.take())
            .ok_or(Issue::Browser)
    }
}

#[uniffi::export]
impl BrowserSignIn {
    /// Read exactly once. The URL is deliberately absent from UI frames,
    /// persisted navigation, logs and Android saved instance state.
    pub async fn start_url(&self) -> Option<String> {
        let result = self.url.lock().ok()?.take()?;
        result.await.ok()
    }

    pub fn cancel(&self) {
        if let Ok(mut sender) = self.cancel.lock() {
            sender.take();
        }
        // Also wake a view whose command lost a race against suspension.
        if let Ok(mut pending) = self.attempt.lock() {
            pending.take();
        }
    }
}

pub(super) async fn sign_in(
    profile: Profile,
    attempt: BrowserAttempt,
    storage: &Storage,
    reply: &mut oneshot::Sender<Reply>,
) -> Result<Option<Session>, Issue> {
    let origin = profile.auth_origin()?;
    run(profile, &origin, attempt, storage, reply).await
}

async fn run(
    profile: Profile,
    origin: &str,
    attempt: BrowserAttempt,
    storage: &Storage,
    reply: &mut oneshot::Sender<Reply>,
) -> Result<Option<Session>, Issue> {
    let BrowserAttempt {
        provider,
        locale,
        ready,
        mut cancelled,
    } = attempt;
    let client = profile.client()?;
    let receive = async {
        let prepared = client
            .prepare_native_oauth_handoff()
            .await
            .map_err(|_| Issue::Browser)?;
        let listener = HandoffListener::bind_localized(&locale).map_err(|_| Issue::Browser)?;
        let start = listener.start_url(
            origin,
            provider.key(),
            prepared.session_id(),
            prepared.request_id(),
        );
        ready.send(start).map_err(|_| Issue::Browser)?;
        let (grant, browser) = listener
            .receive(&prepared)
            .await
            .map_err(|_| Issue::Browser)?;
        Ok::<_, Issue>((listener, prepared, grant, browser))
    };
    let (listener, prepared, grant, browser) = tokio::select! {
        biased;
        _ = &mut cancelled => return Ok(None),
        _ = reply.closed() => return Ok(None),
        result = timeout(ATTEMPT_TIMEOUT, receive) => result.map_err(|_| Issue::Browser)??,
    };
    // A valid, explicitly confirmed return commits the attempt. Closing
    // the browser after the return must not race session publication.
    let outcome = async {
        let response = timeout(
            std::time::Duration::from_secs(20),
            client.redeem_native_oauth_handoff(prepared, grant),
        )
        .await
        .map_err(|_| Issue::Browser)?
        .map_err(|_| Issue::Browser)?;
        finish_sign_in(client, response.id, storage, reply).await
    }
    .await;
    drop(listener);
    browser.finish(outcome.as_ref().map(|_| true).map_err(|_| ()));
    outcome.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Route;

    #[test]
    fn only_hosted_profiles_can_open_the_work_broker() {
        let local = Profile::local(
            "http://127.0.0.1:9000",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
        )
        .unwrap();
        assert!(local.auth_origin().is_err());
        for route in [Route::Dev, Route::DevRelay] {
            assert_eq!(
                Profile::hosted_dev(route).unwrap().auth_origin().unwrap(),
                "https://auth-dev.maple.ai"
            );
        }
    }

    #[tokio::test]
    async fn one_start_per_form_and_cancellation_before_or_after_admission() {
        let form = browser_sign_in(SignInProvider::Apple, "ko".into());
        form.cancel();
        assert!(form.take().is_err());
        assert!(form.start_url().await.is_none());

        let form = browser_sign_in(SignInProvider::Google, "de".into());
        let attempt = form.take().unwrap();
        assert!(form.take().is_err());
        attempt.ready.send("start".into()).unwrap();
        assert_eq!(form.start_url().await.as_deref(), Some("start"));
        assert!(form.start_url().await.is_none());
        drop(form);
        assert!(attempt.cancelled.await.is_err());
    }

    #[test]
    fn new_password_policy_does_not_change_existing_login() {
        use crate::Credentials;
        let register = |password: &str, repeat: &str| {
            Credentials::register(
                " Test@Example.invalid ".into(),
                password.into(),
                repeat.into(),
            )
        };
        for input in ["x".repeat(7), "a".repeat(65), "á".repeat(7)] {
            assert!(matches!(register(&input, &input), Err(Issue::NewPassword)));
        }
        for input in ["Á".repeat(8), "🤝".repeat(64), "  Keep me ".to_string()] {
            let form = register(&input, &input).unwrap();
            assert_eq!(form.email, "test@example.invalid");
            assert_eq!(form.password.as_str(), input);
        }
        assert!(matches!(
            register("password-1", "password-2"),
            Err(Issue::PasswordMismatch)
        ));
        assert!(
            !Credentials::new("login@example.invalid".into(), "short".into())
                .unwrap()
                .register
        );
    }

    #[tokio::test]
    async fn closing_the_form_stops_a_pending_browser_before_an_sdk_call() {
        let profile = Profile::local(
            "http://127.0.0.1:9000",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
        )
        .unwrap();
        let form = browser_sign_in(SignInProvider::Github, "en".into());
        let attempt = form.take().unwrap();
        let (mut reply, _rx) = oneshot::channel();
        form.cancel();
        let storage = crate::storage::test_slot(profile);
        assert!(
            run(profile, &profile.origin(), attempt, &storage, &mut reply)
                .await
                .unwrap()
                .is_none()
        );
        assert!(form.start_url().await.is_none());
        assert!(storage.load().unwrap().is_none());
    }
}
