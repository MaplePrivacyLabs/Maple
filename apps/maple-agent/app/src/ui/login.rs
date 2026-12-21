//! Sign-in screen: email and password, an anonymous account id and
//! password, or OAuth (GitHub, Google, Apple) against the OpenSecret backend.

use std::sync::Arc;

use gpui::{
    AppContext, Context, Div, Entity, EventEmitter, Render, Subscription, Window, div, prelude::*,
};
use zeroize::Zeroizing;

use super::i18n::{MessageCache, UiText, tr};
use crate::backend::{AgentBackend, AuthSession, OAuthProvider};
use crate::ui::icons::wordmark;
use crate::ui::secret_input::{SecretInput, SecretInputSubmitted};
use crate::ui::text_input::TextInput;
use crate::ui::theme;
use crate::ui::widgets;

/// Emitted after the backend validated the credentials. Only the account id
/// crosses the event boundary; the token snapshot stays inside the backend.
pub struct LoginSucceeded(pub String);

const EMPTY_CREDENTIALS_ERROR: &str = "flows-login-empty-credentials";
const EMPTY_GUEST_CREDENTIALS_ERROR: &str = "flows-login-empty-guest-credentials";

/// How the OAuth completion step is presented.
enum OAuthFlow {
    Idle,
    Pending {
        provider: OAuthProvider,
        auth_url: String,
    },
    Hosted {
        provider: OAuthProvider,
    },
}

pub struct LoginScreen {
    backend: Arc<AgentBackend>,
    email_input: Entity<TextInput>,
    /// Account id of an anonymous account, shown instead of the email field.
    account_id_input: Entity<TextInput>,
    password_input: Entity<SecretInput>,
    /// Sign in to an anonymous account with its account id.
    guest: bool,
    /// Paste field for the OAuth redirect URL.
    callback_input: Entity<TextInput>,
    oauth: OAuthFlow,
    /// Backend-call bridges retained for thread-affinity; see
    /// [`crate::ui::task::call`].
    bridged_tasks: std::cell::RefCell<Vec<gpui::Task<()>>>,
    /// Abort backend work when this screen is destroyed, including an OAuth
    /// start that has been scheduled but has not created its native attempt.
    backend_tasks: std::cell::RefCell<Vec<tokio::task::AbortHandle>>,
    subscriptions: Vec<Subscription>,
    error: Option<UiText>,
    deletion_notice: Option<UiText>,
    busy: bool,
    messages: MessageCache,
    /// Records the painted fill and label color of the form's submit.
    #[cfg(test)]
    submit_paint: Option<PaintProbe>,
}

/// Where a test reads a control's painted background and text color.
#[cfg(test)]
type PaintProbe = (
    std::rc::Rc<std::cell::RefCell<gpui::Fill>>,
    std::rc::Rc<std::cell::Cell<Option<gpui::Hsla>>>,
);

impl LoginScreen {
    pub fn new(backend: Arc<AgentBackend>, cx: &mut Context<Self>) -> Self {
        let email = cx.new(|cx| TextInput::localized("flows-login-email", cx).with_tab_index(0));
        let account_id =
            cx.new(|cx| TextInput::localized("flows-login-account-id", cx).with_tab_index(0));
        let password =
            cx.new(|cx| SecretInput::localized("flows-login-password", cx).with_tab_index(1));
        let callback =
            cx.new(|cx| TextInput::localized("flows-login-callback", cx).with_tab_index(0));
        // Each Enter handler receives its own text rather than reading the
        // leased input. SecretInput emits a content-free submission event.
        let weak = cx.entity().downgrade();
        let email_weak = weak.clone();
        email.update(cx, |input, _| {
            input.set_on_enter(move |email_text, _, cx| {
                if let Some(this) = email_weak.upgrade() {
                    this.update(cx, |screen, cx| screen.submit_email(email_text, cx));
                }
            });
        });
        let account_id_weak = weak.clone();
        account_id.update(cx, |input, _| {
            input.set_on_enter(move |account_id, _, cx| {
                if let Some(this) = account_id_weak.upgrade() {
                    this.update(cx, |screen, cx| screen.submit_guest(account_id, cx));
                }
            });
        });
        let oauth_weak = weak;
        callback.update(cx, |input, _| {
            input.set_on_enter(move |redirected, _, cx| {
                if let Some(this) = oauth_weak.upgrade() {
                    this.update(cx, |screen, cx| screen.confirm_oauth(redirected, cx));
                }
            });
        });
        let mut this = Self {
            bridged_tasks: std::cell::RefCell::new(Vec::new()),
            backend_tasks: std::cell::RefCell::new(Vec::new()),
            subscriptions: Vec::new(),
            backend,
            email_input: email,
            account_id_input: account_id,
            password_input: password,
            guest: false,
            callback_input: callback,
            oauth: OAuthFlow::Idle,
            error: None,
            deletion_notice: None,
            busy: false,
            messages: Default::default(),
            #[cfg(test)]
            submit_paint: None,
        };
        this.subscriptions.push(cx.subscribe(
            &this.password_input,
            |this, _input, _event: &SecretInputSubmitted, cx| this.submit_current(cx),
        ));
        let backend = this.backend.clone();
        // This safe status includes no token, deletion secret or server guess.
        // Keep its callback separate from sign-in's busy lifecycle.
        let bridge = super::task::call_semantic(
            &this.backend,
            async move {
                backend
                    .call_presented::<Option<crate::backend::AccountDeletionStatus>>(
                        "account_deletion_status",
                        (),
                    )
                    .await
            },
            "flows-login-task-cancelled",
            cx,
            |this, result, cx| {
                if let Ok(Some(status)) = result {
                    this.deletion_notice = Some(deletion_status_text(status));
                    cx.notify();
                }
            },
        );
        super::task::retain(&this.bridged_tasks, bridge);
        this
    }

    /// Validate before consuming the control's value. An ignored submission
    /// must not discard a password typed while another call is pending.
    fn take_credentials(
        &mut self,
        identity: String,
        cx: &mut Context<Self>,
    ) -> Option<(String, Zeroizing<String>)> {
        if self.busy {
            return None;
        }
        if self.deletion_notice.is_some() {
            cx.notify();
            return None;
        }
        if identity.trim().is_empty() || self.password_input.read(cx).is_empty() {
            self.error = Some(UiText::key(if self.guest {
                EMPTY_GUEST_CREDENTIALS_ERROR
            } else {
                EMPTY_CREDENTIALS_ERROR
            }));
            cx.notify();
            return None;
        }
        // Account passwords retain their exact bytes. The local store's NFC
        // password policy does not apply to existing OpenSecret accounts.
        let password = self
            .password_input
            .update(cx, |input, cx| input.take_secret(cx));
        Some((identity, password))
    }

    fn submit_email(&mut self, email: String, cx: &mut Context<Self>) {
        let Some((email, mut password)) = self.take_credentials(email, cx) else {
            return;
        };
        let backend = self.begin(cx);
        self.call(
            async move {
                // Keep the allocation zeroizing until the typed backend API
                // requires an owned String. Move it without making a UI copy;
                // the backend/SDK own their subsequent serialization copies.
                backend
                    .call_presented::<AuthSession>("login", (email, std::mem::take(&mut *password)))
                    .await
            },
            cx,
            |this, result, cx| match result {
                Ok(session) => cx.emit(LoginSucceeded(session.user_id)),
                // The backend already sanitizes its own error strings.
                Err(message) => this.error = Some(message),
            },
        );
    }

    fn submit_guest(&mut self, account_id: String, cx: &mut Context<Self>) {
        let Some((account_id, mut password)) = self.take_credentials(account_id, cx) else {
            return;
        };
        let backend = self.begin(cx);
        self.call(
            async move {
                backend
                    .call_presented::<AuthSession>(
                        "login_guest",
                        (account_id, std::mem::take(&mut *password)),
                    )
                    .await
            },
            cx,
            |this, result, cx| match result {
                Ok(session) => cx.emit(LoginSucceeded(session.user_id)),
                Err(message) => this.error = Some(message),
            },
        );
    }

    fn submit_current(&mut self, cx: &mut Context<Self>) {
        if self.guest {
            let account_id = self.account_id_input.read(cx).text();
            self.submit_guest(account_id, cx);
        } else {
            let email = self.email_input.read(cx).text();
            self.submit_email(email, cx);
        }
    }

    /// Switch between email and anonymous account sign-in. The typed
    /// password stays; it belongs to whichever account the user picks.
    fn set_guest(&mut self, guest: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.guest = guest;
        self.error = None;
        cx.notify();
    }

    /// Enter the busy state for a backend call and hand back the backend
    /// for the future to own.
    fn begin(&mut self, cx: &mut Context<Self>) -> Arc<AgentBackend> {
        self.busy = true;
        self.error = None;
        cx.notify();
        self.backend.clone()
    }

    /// Run a backend call; `then` runs after the busy state is cleared.
    fn call<T, F>(
        &self,
        future: F,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<T, UiText>, &mut Context<Self>) + 'static,
    ) where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T, crate::backend::HostFailure>> + Send + 'static,
    {
        let task = self.backend.spawn(future);
        let mut tasks = self.backend_tasks.borrow_mut();
        if tasks.len() >= 16 {
            tasks.retain(|task| !task.is_finished());
        }
        tasks.push(task.abort_handle());
        drop(tasks);
        // Keep the same thread-affinity bridge as ui::task::call, with an
        // abort handle owned by this login screen. cx.spawn receives only a
        // WeakEntity; waiting for the browser cannot keep the screen alive.
        let bridge = cx.spawn(async move |this, cx| {
            let result = super::task::completion(task.await, "flows-login-task-cancelled")
                .map_err(UiText::from);
            this.update(cx, |this, cx| {
                this.busy = false;
                then(this, result, cx);
                cx.notify();
            })
            .ok();
        });
        crate::ui::task::retain(&self.bridged_tasks, bridge);
    }

    fn submit_clicked(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_current(cx);
    }

    fn start_oauth(&mut self, provider: OAuthProvider, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.deletion_notice.is_some() {
            cx.notify();
            return;
        }
        let backend = self.begin(cx);
        let locale = super::i18n::current_locale().to_string();
        self.call(
            async move {
                // Older remote hosts only know the original OAuth method.
                if backend.remote_host().is_some() {
                    backend.call_presented("oauth_start", (provider,)).await
                } else {
                    backend
                        .call_presented("oauth_start_localized", (provider, locale))
                        .await
                }
            },
            cx,
            move |this, result, cx| match result {
                Ok(_) if this.backend.uses_hosted_oauth() => {
                    this.oauth = OAuthFlow::Hosted { provider };
                    let backend = this.begin(cx);
                    this.call(
                        async move {
                            backend
                                .call_presented("oauth_wait_for_handoff", (provider,))
                                .await
                        },
                        cx,
                        Self::oauth_completed,
                    );
                }
                Ok(auth_url) => this.oauth = OAuthFlow::Pending { provider, auth_url },
                Err(message) => this.error = Some(message),
            },
        );
    }

    fn confirm_oauth(&mut self, redirected: String, cx: &mut Context<Self>) {
        let OAuthFlow::Pending { provider, .. } = self.oauth else {
            return;
        };
        if self.busy {
            return;
        }
        if redirected.trim().is_empty() {
            self.error = Some(UiText::key("flows-login-paste-required"));
            cx.notify();
            return;
        }
        let backend = self.begin(cx);
        self.call(
            async move {
                backend
                    .call_presented("oauth_complete", (provider, redirected))
                    .await
            },
            cx,
            Self::oauth_completed,
        );
    }

    fn oauth_completed(&mut self, result: Result<AuthSession, UiText>, cx: &mut Context<Self>) {
        match result {
            // Success means native authentication is already installed. If
            // Back raced with its queued UI receipt, follow
            // that committed account instead of leaving a signed-out form
            // over a live session. `busy` prevents another sign-in until
            // this completion is delivered.
            Ok(session) => cx.emit(LoginSucceeded(session.user_id)),
            Err(_) if matches!(self.oauth, OAuthFlow::Idle) => {}
            Err(message) => self.error = Some(message),
        }
    }

    fn cancel_oauth(&mut self, cx: &mut Context<Self>) {
        self.backend.cancel_oauth();
        self.oauth = OAuthFlow::Idle;
        self.error = None;
        self.callback_input.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }
}

impl Drop for LoginScreen {
    fn drop(&mut self) {
        // The screen owns the native attempt, including any loopback socket.
        // The bridge holds only a weak view handle while awaiting it.
        self.backend.cancel_oauth();
        // Dropping a Tokio JoinHandle merely detaches it. Abort explicitly
        // so a not-yet-polled start cannot open a browser after cancellation.
        for task in self.backend_tasks.get_mut() {
            task.abort();
        }
    }
}

impl EventEmitter<LoginSucceeded> for LoginScreen {}

impl LoginScreen {
    fn probe(
        &self,
        button: crate::ui::motion::HoverBackground,
    ) -> crate::ui::motion::HoverBackground {
        #[cfg(test)]
        if let Some((fill, text)) = &self.submit_paint {
            return button.observe_paint(fill.clone(), text.clone());
        }
        button
    }
}

impl Render for LoginScreen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy;
        let mut card = div()
            .flex()
            .flex_col()
            .gap_3()
            .w(gpui::px(380.))
            .p_6()
            .rounded(theme::RADIUS_XL)
            .bg(gpui::rgb(theme::bg_elevated()))
            .border_1()
            .border_color(gpui::rgb(theme::border()))
            .when(
                busy && !matches!(self.oauth, OAuthFlow::Hosted { .. }),
                |container| container.opacity(theme::BUSY_FORM_OPACITY),
            )
            .tab_group()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(wordmark(gpui::px(22.), theme::text_primary()))
                    .child(div()),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(gpui::rgb(theme::text_secondary()))
                    .child(self.messages.get(
                        "flows-login-destination",
                        [("url", self.backend.api_url().to_owned().into())],
                    )),
            );

        match &self.oauth {
            OAuthFlow::Idle if self.deletion_notice.is_some() => {
                card = card.child(widgets::banner(
                    widgets::Tone::Warning,
                    self.deletion_notice
                        .as_ref()
                        .map(UiText::resolve)
                        .unwrap_or_default(),
                ));
            }
            OAuthFlow::Idle if self.guest => {
                card = card
                    .child(
                        div()
                            .text_sm()
                            .text_color(gpui::rgb(theme::text_primary()))
                            .child(tr("flows-login-anonymous")),
                    )
                    .child(field(
                        &tr("flows-login-account-id"),
                        self.account_id_input.clone(),
                    ))
                    .child(field(
                        &tr("flows-login-password"),
                        self.password_input.clone(),
                    ))
                    .child(self.probe(submit_button(busy, cx)))
                    .child(
                        widgets::ghost_button("guest-cancel")
                            .debug_selector(|| "guest-cancel".to_string())
                            .w_full()
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _event, _window, cx| {
                                    this.set_guest(false, cx);
                                }))
                            })
                            .child(gpui::text!(tr("flows-login-back"))),
                    );
            }
            OAuthFlow::Idle => {
                card = card
                    .child(field(&tr("flows-login-email"), self.email_input.clone()))
                    .child(field(
                        &tr("flows-login-password"),
                        self.password_input.clone(),
                    ))
                    .child(self.probe(submit_button(busy, cx)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .h(gpui::px(1.))
                                    .flex_1()
                                    .bg(gpui::rgb(theme::border_subtle())),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(gpui::rgb(theme::text_muted()))
                                    .child(tr("flows-login-or")),
                            )
                            .child(
                                div()
                                    .h(gpui::px(1.))
                                    .flex_1()
                                    .bg(gpui::rgb(theme::border_subtle())),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(oauth_button(OAuthProvider::Github, busy, cx))
                            .child(oauth_button(OAuthProvider::Google, busy, cx))
                            .child(oauth_button(OAuthProvider::Apple, busy, cx))
                            .child(
                                widgets::secondary_button("login-guest")
                                    .debug_selector(|| "login-guest".to_string())
                                    .flex_1()
                                    .px_3()
                                    .when(!busy, |el| {
                                        el.on_click(cx.listener(|this, _event, _window, cx| {
                                            this.set_guest(true, cx);
                                        }))
                                    })
                                    .child(gpui::text!(tr("flows-login-anon"))),
                            ),
                    );
            }
            OAuthFlow::Pending { provider, auth_url } => {
                card = card
                    .child(
                        div()
                            .text_sm()
                            .text_color(gpui::rgb(theme::text_primary()))
                            .child(self.messages.get(
                                "flows-login-provider",
                                [("provider", provider.label().into())],
                            )),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(gpui::rgb(theme::text_secondary()))
                            .child(tr("flows-login-paste-instructions")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(gpui::rgb(theme::text_muted()))
                            .line_clamp(2)
                            .child(auth_url.clone()),
                    )
                    .child(field("", self.callback_input.clone()))
                    .child(
                        self.probe(widgets::primary_button("oauth-confirm"))
                            .debug_selector(|| "oauth-confirm".to_string())
                            .w_full()
                            .when(busy, busy_submit)
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _event, _window, cx| {
                                    let redirected = this.callback_input.read(cx).text();
                                    this.confirm_oauth(redirected, cx);
                                }))
                            })
                            .child(gpui::text!(if busy {
                                tr("flows-login-completing")
                            } else {
                                tr("flows-login-complete")
                            })),
                    )
                    .child(
                        widgets::ghost_button("oauth-cancel")
                            .debug_selector(|| "oauth-cancel".to_string())
                            .w_full()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.cancel_oauth(cx);
                            }))
                            .child(gpui::text!(tr("flows-login-back"))),
                    );
            }
            OAuthFlow::Hosted { provider } => {
                card = card
                    .child(
                        div()
                            .text_sm()
                            .text_color(gpui::rgb(theme::text_primary()))
                            .child(self.messages.get(
                                "flows-login-provider",
                                [("provider", provider.label().into())],
                            )),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(gpui::rgb(theme::text_secondary()))
                            .child(tr("flows-login-hosted-instructions")),
                    )
                    .when(busy, |card| {
                        card.child(
                            div()
                                .text_sm()
                                .text_color(gpui::rgb(theme::text_muted()))
                                .child(tr("flows-login-waiting")),
                        )
                    })
                    .child(
                        widgets::ghost_button("oauth-cancel")
                            .debug_selector(|| "oauth-cancel".to_string())
                            .w_full()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.cancel_oauth(cx);
                            }))
                            .child(gpui::text!(tr("flows-login-back"))),
                    );
            }
        }

        if let Some(message) = self.error.clone() {
            card = card.child(widgets::banner(widgets::Tone::Error, message));
        }

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .justify_center()
            .items_center()
            .bg(gpui::rgb(theme::bg_app()))
            .child(crate::ui::titlebar::drag_strip())
            .child(card)
    }
}

fn submit_button(busy: bool, cx: &mut Context<LoginScreen>) -> crate::ui::motion::HoverBackground {
    widgets::primary_button("login-submit")
        .debug_selector(|| "login-submit".to_string())
        .w_full()
        .mt_1()
        .when(busy, busy_submit)
        .when(!busy, |el| {
            el.on_click(cx.listener(LoginScreen::submit_clicked))
        })
        .child(gpui::text!(if busy {
            tr("flows-login-signing-in").to_string()
        } else {
            tr("flows-login-sign-in").to_string()
        }))
}

/// The busy look of a sign-in form's submit (password, guest and OAuth
/// paste): a neutral pill that keeps its fill under the pointer and while
/// pressed, with a label that reads at 4.5:1 inside the faded form. Replaces
/// the accent fill and its `on_accent` label, which is dark in some themes.
fn busy_submit(button: crate::ui::motion::HoverBackground) -> crate::ui::motion::HoverBackground {
    let fill = gpui::rgb(theme::busy_button_fill());
    button
        .bg(fill)
        .highlighted(false)
        .active(move |style| style.bg(fill))
        .text_color(gpui::rgb(theme::busy_button_text()))
}

fn deletion_status_text(status: crate::backend::AccountDeletionStatus) -> UiText {
    match status.label.as_deref() {
        Some("deletion-pending") => UiText::key("runtime-error-deletion-pending"),
        _ => status.message.into(),
    }
}

fn oauth_button(
    provider: OAuthProvider,
    busy: bool,
    cx: &mut Context<LoginScreen>,
) -> crate::ui::motion::HoverBackground {
    widgets::secondary_button(gpui::SharedString::from(format!(
        "oauth-{}",
        provider.label().to_lowercase()
    )))
    .flex_1()
    .px_3()
    .when(!busy, |el| {
        el.on_click({
            cx.listener(move |this, _event, _window, cx| {
                this.start_oauth(provider, cx);
            })
        })
    })
    .child(gpui::text!(provider.label().to_string()))
}

fn field(label: &str, input: impl IntoElement) -> Div {
    let mut container = div().flex().flex_col().gap_1();
    if !label.is_empty() {
        container = container.child(
            div()
                .text_sm()
                .text_color(gpui::rgb(theme::text_secondary()))
                .child(label.to_string()),
        );
    }
    container.child(widgets::input_frame().child(input))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Focusable, TestAppContext, px, size};
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn deletion_status_retains_semantics_and_legacy_fallback() {
        let _locale = super::super::i18n::TestLocalizationGuard::enable();
        for label in [None, Some("deletion-pending"), Some("future-status")] {
            let status = serde_json::from_value(serde_json::json!({
                "user_id":"account", "started_ms":0, "message":"Legacy diagnostic", "label":label
            }))
            .unwrap();
            let notice = deletion_status_text(status);
            super::super::i18n::apply_preference(Some("en"));
            let english = notice.resolve();
            super::super::i18n::apply_preference(Some("es"));
            if label == Some("deletion-pending") {
                assert_ne!(notice.resolve(), english);
                assert!(english.contains("unknown outcome"));
            } else {
                assert_eq!(notice.resolve().as_ref(), "Legacy diagnostic");
            }
            super::super::i18n::apply_preference(Some("en"));
            assert_eq!(notice.resolve(), english);
        }
    }

    #[gpui::test]
    fn unresolved_account_deletion_blocks_password_and_oauth_without_reconstructing_credentials(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let screen = cx.new(|cx| LoginScreen::new(backend, cx));
        screen.update(cx, |screen, cx| {
            screen.deletion_notice = Some(
                "The server outcome is unknown. This version's local history is retained.".into(),
            );
            screen.password_input.update(cx, |input, cx| {
                assert!(input.replace_secret(Zeroizing::new("synthetic-password".into()), cx));
            });
            screen.submit_email("synthetic@example.test".into(), cx);
            assert!(!screen.busy);
            assert!(screen.error.is_none());
            screen.start_oauth(OAuthProvider::Github, cx);
            assert!(!screen.busy);
            assert!(matches!(screen.oauth, OAuthFlow::Idle));
            assert!(
                screen
                    .deletion_notice
                    .as_ref()
                    .unwrap()
                    .resolve()
                    .contains("history is retained")
            );
        });
    }

    #[gpui::test]
    fn language_switch_reformats_validation_without_consuming_credentials(cx: &mut TestAppContext) {
        let _locale = super::super::i18n::TestLocalizationGuard::enable();
        cx.executor().allow_parking();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let screen = cx.new(|cx| LoginScreen::new(backend, cx));
        screen.update(cx, |screen, cx| {
            screen.password_input.update(cx, |input, cx| {
                input.replace_secret(Zeroizing::new("synthetic password".into()), cx);
            });
            assert!(screen.take_credentials(String::new(), cx).is_none());
            for (locale, expected) in [
                ("en", "Enter your email and password"),
                ("es", "Ingresa tu correo electrónico y contraseña"),
                ("en", "Enter your email and password"),
            ] {
                super::super::i18n::apply_preference(Some(locale));
                assert_eq!(screen.error.as_ref().unwrap().resolve().as_ref(), expected);
                screen
                    .password_input
                    .read(cx)
                    .with_secret(|secret| assert_eq!(secret, "synthetic password"));
                assert!(!screen.busy);
                assert!(matches!(screen.oauth, OAuthFlow::Idle));
            }
            screen.error = Some("external error 그대로".into());
            super::super::i18n::apply_preference(Some("es"));
            assert_eq!(
                screen.error.as_ref().unwrap().resolve().as_ref(),
                "external error 그대로"
            );
        });
    }

    struct LoginHost {
        screen: Entity<LoginScreen>,
    }

    impl Render for LoginHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.screen.clone())
        }
    }

    /// While a sign-in runs, the password, guest and OAuth-paste forms draw
    /// their submit as the shared neutral busy pill with a body-text label,
    /// at rest, under the pointer and while pressed. With the accent's
    /// foreground (dark in Dracula) it was unreadable.
    #[gpui::test]
    fn busy_submit_is_a_readable_neutral_pill_in_every_form(cx: &mut TestAppContext) {
        use gpui::{Modifiers, MouseButton};
        let _theme = crate::ui::theme::TestThemeGuard::acquire();
        cx.executor().allow_parking();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let fill = Rc::new(RefCell::new(gpui::Fill::default()));
        let label = Rc::new(std::cell::Cell::new(None));
        let screen = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut screen = LoginScreen::new(backend, cx);
            screen.submit_paint = Some((fill.clone(), label.clone()));
            screen
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| LoginHost {
            screen: screen.clone(),
        });
        cx.simulate_resize(size(px(900.), px(700.)));
        for preference in [
            theme::Preference::Finish(theme::Finish::Titanium),
            theme::Preference::Finish(theme::Finish::Carbon),
            theme::Preference::Finish(theme::Finish::Dracula),
            theme::Preference::Finish(theme::Finish::Enamel),
        ] {
            cx.update(|_window, app| theme::apply_preference(preference, app));
            for (form, selector) in [
                ("password", "login-submit"),
                ("guest", "login-submit"),
                ("oauth paste", "oauth-confirm"),
            ] {
                screen.update(cx, |screen, cx| {
                    screen.busy = false;
                    screen.set_guest(form == "guest", cx);
                    screen.oauth = if form == "oauth paste" {
                        OAuthFlow::Pending {
                            provider: OAuthProvider::Google,
                            auth_url: "https://example.test/authorize".to_string(),
                        }
                    } else {
                        OAuthFlow::Idle
                    };
                    screen.busy = true;
                    cx.notify();
                });
                cx.run_until_parked();
                let expected_fill = gpui::Fill::from(gpui::rgb(theme::busy_button_fill()));
                let expected_label: Option<gpui::Hsla> =
                    Some(gpui::rgb(theme::busy_button_text()).into());
                let bounds = cx
                    .debug_bounds(selector)
                    .unwrap_or_else(|| panic!("{form}: busy submit renders"));
                cx.simulate_mouse_move(bounds.center(), None, Modifiers::default());
                assert_eq!(
                    *fill.borrow(),
                    expected_fill,
                    "{preference:?} {form}: hovered"
                );
                assert_eq!(label.get(), expected_label, "{preference:?} {form}: label");
                cx.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
                assert_eq!(
                    *fill.borrow(),
                    expected_fill,
                    "{preference:?} {form}: pressed"
                );
                cx.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
                cx.simulate_mouse_move(gpui::point(px(5.), px(5.)), None, Modifiers::default());
                assert_eq!(
                    *fill.borrow(),
                    expected_fill,
                    "{preference:?} {form}: at rest"
                );
                screen.update(cx, |screen, _| assert!(screen.busy, "{form}: still busy"));
            }
        }
        // The probe follows the real button: an idle form paints the accent.
        screen.update(cx, |screen, cx| {
            screen.busy = false;
            screen.set_guest(false, cx);
            screen.oauth = OAuthFlow::Idle;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            *fill.borrow(),
            gpui::Fill::from(gpui::rgb(theme::accent_fill()))
        );
    }

    #[gpui::test]
    fn account_password_moves_exact_bytes_only_after_submission_is_admitted(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let screen = cx.new(|cx| LoginScreen::new(backend, cx));
        // Decomposed Unicode and surrounding spaces are valid existing account
        // password bytes; applying the store-password NFC/trim policy changes
        // the credential. This fixture contains no real account secret.
        const PASSWORD: &str = "  e\u{301}😀 fixture  ";
        screen.update(cx, |screen, cx| {
            let address = screen.password_input.update(cx, |input, cx| {
                assert!(input.replace_secret(Zeroizing::new(PASSWORD.into()), cx));
                input.with_secret(|secret| {
                    assert_eq!(secret.as_bytes(), PASSWORD.as_bytes());
                    secret.as_ptr()
                })
            });
            assert!(screen.take_credentials("  ".into(), cx).is_none());
            assert_eq!(
                screen.error.as_ref().map(UiText::resolve).as_deref(),
                Some(tr(EMPTY_CREDENTIALS_ERROR).as_ref())
            );
            screen.error = None;
            screen.busy = true;
            assert!(
                screen
                    .take_credentials("fixture@example.test".into(), cx)
                    .is_none()
            );
            assert!(screen.error.is_none());
            screen.busy = false;
            screen.deletion_notice = Some("Deletion outcome pending".into());
            assert!(
                screen
                    .take_credentials("fixture@example.test".into(), cx)
                    .is_none()
            );
            assert!(screen.error.is_none());
            screen.password_input.read(cx).with_secret(|secret| {
                assert_eq!(secret.as_bytes(), PASSWORD.as_bytes());
                assert_eq!(secret.as_ptr(), address);
            });
            screen.deletion_notice = None;
            let (email, password) = screen
                .take_credentials("fixture@example.test".into(), cx)
                .expect("valid credentials must transfer ownership");
            assert_eq!(email, "fixture@example.test");
            assert_eq!(password.as_bytes(), PASSWORD.as_bytes());
            assert_eq!(password.as_ptr(), address, "submit must move, not clone");
            assert!(screen.password_input.read(cx).is_empty());
        });
    }

    #[gpui::test]
    fn email_enter_submits_without_reentrant_field_access(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let screen = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            LoginScreen::new(backend, cx)
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| LoginHost {
            screen: screen.clone(),
        });
        cx.simulate_resize(size(px(900.), px(700.)));
        let email_focus =
            cx.update(|_window, app| screen.read(app).email_input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&email_focus, app));
        cx.simulate_input("fixture@example.test");
        cx.simulate_keystrokes("enter");
        cx.update(|_window, app| {
            let screen = screen.read(app);
            assert!(!screen.busy);
            assert_eq!(
                screen.error.as_ref().map(UiText::resolve).as_deref(),
                Some(tr(EMPTY_CREDENTIALS_ERROR).as_ref())
            );
        });
    }

    #[gpui::test]
    fn oauth_paste_enter_confirms_without_reentrant_field_access(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let screen = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut screen = LoginScreen::new(backend, cx);
            screen.oauth = OAuthFlow::Pending {
                provider: OAuthProvider::Google,
                auth_url: "https://example.test/authorize".to_string(),
            };
            screen
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| LoginHost {
            screen: screen.clone(),
        });
        cx.simulate_resize(size(px(900.), px(700.)));
        let callback_focus =
            cx.update(|_window, app| screen.read(app).callback_input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&callback_focus, app));
        cx.simulate_keystrokes("enter");
        cx.update(|_window, app| {
            let screen = screen.read(app);
            assert!(!screen.busy);
            assert_eq!(
                screen.error.as_ref().map(UiText::resolve).as_deref(),
                Some(tr("flows-login-paste-required").as_ref())
            );
        });
        // The pasted URL starts the completion: it either still runs or has
        // failed with an error of its own, since no sign-in was begun here.
        cx.simulate_input("http://127.0.0.1:1/callback?code=fixture&state=fixture");
        cx.simulate_keystrokes("enter");
        cx.update(|_window, app| {
            let screen = screen.read(app);
            assert!(
                screen.busy
                    || screen
                        .error
                        .as_ref()
                        .is_some_and(|error| error.resolve() != tr("flows-login-paste-required")),
                "Enter on a pasted URL must start the completion"
            );
        });
    }

    #[gpui::test]
    fn tab_reaches_password_and_enter_submits(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let backend = Arc::new(
            AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new()).unwrap(),
        );
        let screen = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            LoginScreen::new(backend, cx)
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| LoginHost {
            screen: screen.clone(),
        });
        cx.simulate_resize(size(px(900.), px(700.)));
        let (email_focus, password_focus) = cx.update(|_window, app| {
            let screen = screen.read(app);
            (
                screen.email_input.read(app).focus_handle(app),
                screen.password_input.read(app).focus_handle(app),
            )
        });
        cx.update(|window, app| window.focus(&email_focus, app));
        cx.simulate_input("user@example.com");
        cx.simulate_keystrokes("tab");
        cx.update(|window, _app| {
            assert!(
                password_focus.is_focused(window),
                "tab from the email field must focus the password field"
            );
        });
        cx.simulate_keystrokes("shift-tab");
        cx.update(|window, _app| {
            assert!(
                email_focus.is_focused(window),
                "shift-tab from the password field must return to the email field"
            );
        });
        cx.simulate_keystrokes("tab");
        // Enter on an empty password reaches the submit path without a
        // backend call, so its validation error is the deterministic proof
        // that Enter submits from this field.
        cx.simulate_keystrokes("enter");
        cx.update(|_window, app| {
            let screen = screen.read(app);
            assert!(!screen.busy);
            assert_eq!(
                screen.error.as_ref().map(UiText::resolve).as_deref(),
                Some(tr(EMPTY_CREDENTIALS_ERROR).as_ref()),
                "enter in the empty password field must submit"
            );
        });
        // With both fields filled the submit clears that error and starts
        // the backend call. `simulate_keystrokes` runs until parked, so the
        // unreachable backend may already have answered; either the call is
        // still in flight or it failed with a backend message.
        cx.simulate_input("hunter2");
        cx.simulate_keystrokes("enter");
        cx.update(|_window, app| {
            let screen = screen.read(app);
            assert!(
                screen.password_input.read(app).is_empty(),
                "an admitted submission transfers the control's secret"
            );
            assert_ne!(
                screen.error.as_ref().map(UiText::resolve).as_deref(),
                Some(tr(EMPTY_CREDENTIALS_ERROR).as_ref())
            );
            assert!(
                screen.busy || screen.error.is_some(),
                "enter in the filled password field must start the sign-in"
            );
        });
    }

    #[gpui::test]
    fn anonymous_account_signs_in_with_account_id(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let screen = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            LoginScreen::new(backend, cx)
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| LoginHost {
            screen: screen.clone(),
        });
        cx.simulate_resize(size(px(900.), px(700.)));
        cx.update(|_window, app| {
            screen.update(app, |screen, cx| {
                screen.error = Some("stale".into());
                screen.set_guest(true, cx);
                assert!(screen.guest);
                assert!(screen.error.is_none());
            })
        });
        let (account_focus, password_focus) = cx.update(|_window, app| {
            let screen = screen.read(app);
            (
                screen.account_id_input.read(app).focus_handle(app),
                screen.password_input.read(app).focus_handle(app),
            )
        });
        cx.update(|window, app| window.focus(&account_focus, app));
        cx.simulate_input("00000000-0000-4000-8000-000000000000");
        cx.simulate_keystrokes("enter");
        cx.update(|_window, app| {
            assert_eq!(
                screen
                    .read(app)
                    .error
                    .as_ref()
                    .map(UiText::resolve)
                    .as_deref(),
                Some(tr(EMPTY_GUEST_CREDENTIALS_ERROR).as_ref())
            );
        });
        cx.simulate_keystrokes("tab");
        cx.update(|window, _app| assert!(password_focus.is_focused(window)));
        // The filled form goes to the anonymous sign-in, not the email one:
        // the unreachable backend either still runs it or reports its error.
        cx.simulate_input("fixture");
        cx.simulate_keystrokes("enter");
        cx.update(|_window, app| {
            let screen = screen.read(app);
            assert!(screen.password_input.read(app).is_empty());
            assert_ne!(
                screen.error.as_ref().map(UiText::resolve).as_deref(),
                Some(tr(EMPTY_GUEST_CREDENTIALS_ERROR).as_ref())
            );
            assert!(screen.busy || screen.error.is_some());
        });
        cx.update(|_window, app| {
            screen.update(app, |screen, cx| {
                screen.busy = false;
                screen.set_guest(false, cx);
                assert!(!screen.guest);
            })
        });
    }

    #[gpui::test]
    fn oauth_committed_success_is_delivered_when_back_precedes_ui_receipt(cx: &mut TestAppContext) {
        assert_committed_success_after_back(
            OAuthFlow::Pending {
                provider: OAuthProvider::Github,
                auth_url: "https://example.com/authorize".to_string(),
            },
            cx,
        );
    }

    #[gpui::test]
    fn hosted_oauth_committed_success_is_delivered_after_back(cx: &mut TestAppContext) {
        assert_committed_success_after_back(
            OAuthFlow::Hosted {
                provider: OAuthProvider::Github,
            },
            cx,
        );
    }

    fn assert_committed_success_after_back(flow: OAuthFlow, cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let backend = Arc::new(
            AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new()).unwrap(),
        );
        let screen = cx.new(|cx| LoginScreen::new(backend, cx));
        let signed_in = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&signed_in);
        let _subscription = cx.update(|cx| {
            cx.subscribe(&screen, move |_, event: &LoginSucceeded, _| {
                observed.borrow_mut().push(event.0.clone());
            })
        });

        // The backend has completed publication, but its bridge has not
        // delivered the successful result to the login screen yet.
        let committed = Ok(AuthSession {
            user_id: "oauth-account-fixture".to_string(),
        });
        screen.update(cx, |this, cx| {
            this.oauth = flow;
            this.busy = true;
            this.cancel_oauth(cx);
            assert!(
                this.busy,
                "Back must not admit a replacement sign-in before receipt"
            );
            assert!(matches!(this.oauth, OAuthFlow::Idle));

            // Deliver the same completion handler that the real bridge uses.
            this.busy = false;
            this.oauth_completed(committed, cx);
            assert!(this.error.is_none());
        });
        assert_eq!(&*signed_in.borrow(), &["oauth-account-fixture"]);

        screen.update(cx, |this, cx| {
            this.oauth_completed(Err("Sign in was cancelled. Start again.".into()), cx);
            assert!(
                this.error.is_none(),
                "an actual cancellation stays on the clean login form"
            );
        });
        assert_eq!(signed_in.borrow().len(), 1);
    }

    #[gpui::test]
    fn hosted_wait_has_no_paste_step_and_back_remains_usable(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let backend = Arc::new(
            AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new()).unwrap(),
        );
        let screen = cx.new(|cx| LoginScreen::new(backend, cx));
        screen.update(cx, |this, cx| {
            this.oauth = OAuthFlow::Hosted {
                provider: OAuthProvider::Google,
            };
            this.busy = true;
            cx.notify();
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| LoginHost {
            screen: screen.clone(),
        });
        cx.simulate_resize(size(px(900.), px(700.)));
        assert!(cx.debug_bounds("oauth-confirm").is_none());
        let back = cx
            .debug_bounds("oauth-cancel")
            .expect("cancel while waiting");
        cx.simulate_click(back.center(), gpui::Modifiers::default());
        screen.update(cx, |this, cx| {
            assert!(matches!(this.oauth, OAuthFlow::Idle));
            assert!(this.busy, "wait result must settle before another sign-in");
            this.submit_email(String::new(), cx);
            this.start_oauth(OAuthProvider::Apple, cx);
            assert!(this.error.is_none());
            assert!(matches!(this.oauth, OAuthFlow::Idle));
            assert!(this.busy);
            this.busy = false;
            this.oauth_completed(Err("Sign in was cancelled. Start again.".into()), cx);
            assert!(this.error.is_none());
        });
    }

    #[gpui::test]
    async fn waiting_bridge_drops_view_and_aborts_backend_work(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let backend = Arc::new(
            AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new()).unwrap(),
        );
        let screen = cx.new(|cx| LoginScreen::new(backend.clone(), cx));
        let weak = screen.downgrade();
        let (owned, released) = tokio::sync::oneshot::channel::<()>();
        screen.update(cx, |this, cx| {
            this.oauth = OAuthFlow::Hosted {
                provider: OAuthProvider::Apple,
            };
            this.begin(cx);
            this.call(
                async move {
                    let _owned = owned;
                    std::future::pending::<Result<AuthSession, crate::backend::HostFailure>>().await
                },
                cx,
                LoginScreen::oauth_completed,
            );
        });
        cx.run_until_parked();
        // GPUI queues entity disposal until an App update flushes its effects.
        // Run that cycle so LoginScreen::Drop aborts the pending backend task.
        cx.update(|_| drop(screen));
        cx.run_until_parked();
        assert!(
            weak.upgrade().is_none(),
            "closing the login screen must reach Drop and cancel its native attempt"
        );
        assert!(
            released.await.is_err(),
            "screen disposal must abort, rather than detach, its backend work"
        );
    }
}
