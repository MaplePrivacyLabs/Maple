mod connect;
mod remote;
use remote::Remote;

use connect::Discovery;
use gpui::{Context, Render, SharedString, Task, Window, div, prelude::*, rgb};
use maple_work_mobile::{Account, Credentials, Issue, LocalProfile, Reply, Request};
use maple_work_ui::{
    SignInMethod,
    ios::{self, Form, Label, Messages, Palette},
};

pub fn run() {
    // These are the only project settings consumed by this simulator build.
    // The app never inherits a desktop account or opens a desktop profile.
    let profile = LocalProfile::new(
        option_env!("WORK_SIMULATOR_API").unwrap_or_default(),
        option_env!("WORK_SIMULATOR_PROJECT").unwrap_or_default(),
    );
    ios::run(move |window, cx| {
        cx.observe_window_activation(window, |this: &mut Work, window, cx| {
            if window.is_window_active() {
                this.refresh_remote(window, cx);
            }
        })
        .detach();
        let account = profile.and_then(Account::start);
        let mut app = Work {
            messages: Messages::new(include_str!("local.ftl")),
            notice: Label::text(window),
            button: Label::button(window),
            retry: Label::button(window),
            screen: Screen::Stopped,
            remote: None,
            account: account.ok(),
            task: None,
            expiry: None,
            generation: 0,
        };
        if app.account.is_some() {
            app.send(Request::Restore, window, cx);
        } else {
            Label::show(window, &[&app.notice]);
        }
        app
    });
}

struct Work {
    messages: Messages,
    notice: Label,
    button: Label,
    retry: Label,
    screen: Screen,
    remote: Option<Remote>,
    account: Option<Account>,
    task: Option<Task<()>>,
    expiry: Option<Task<()>>,
    generation: u64,
}

enum Screen {
    Restoring,
    Blocked(Issue),
    Login(Form, Option<Issue>),
    SigningIn,
    Connect(Box<Discovery>),
    SigningOut,
    Stopped,
}

impl Work {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Screen::Login(form, issue) = &mut self.screen else {
            return;
        };
        match Credentials::new(form.account.take(), form.password.take()) {
            Ok(credentials) => self.send(Request::SignIn(credentials), window, cx),
            Err(error) => {
                *issue = Some(error);
                cx.notify();
            }
        }
    }

    fn send(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.account.as_ref() else {
            return;
        };
        match request {
            Request::Restore if matches!(self.screen, Screen::Stopped | Screen::Blocked(_)) => {
                self.screen = Screen::Restoring
            }
            Request::SignIn(_) if matches!(self.screen, Screen::Login(..)) => {
                self.screen = Screen::SigningIn
            }
            Request::Remote(_) if self.remote.is_some() => {}
            Request::Discover if self.remote.is_none() => {
                let Screen::Connect(view) = &mut self.screen else {
                    return;
                };
                if !view.begin() {
                    return;
                }
            }
            Request::SignOut
                if matches!(
                    self.screen,
                    Screen::SigningIn | Screen::Connect(_) | Screen::Restoring | Screen::Blocked(_)
                ) =>
            {
                self.remote = None;
                self.screen = Screen::SigningOut
            }
            _ => return,
        }
        self.expiry = None;
        self.update_labels(window);
        let response = account.request(request);
        self.generation += 1;
        let generation = self.generation;
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = response.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                if !matches!(result, Ok(Reply::Remote(_))) {
                    this.remote = None;
                }
                match result {
                    Ok(Reply::Remote(result)) => this.received(result, window, cx),
                    Ok(Reply::Blocked(issue)) => this.screen = Screen::Blocked(issue),
                    Ok(Reply::SignedIn(info)) => {
                        this.screen = Screen::Connect(Box::new(Discovery::new(info, window)))
                    }
                    Ok(Reply::Computers(result)) => {
                        if let Screen::Connect(view) = &mut this.screen {
                            view.finish(result, window);
                            this.schedule_expiry(window, cx);
                        }
                    }
                    Ok(Reply::SignedOut(issue)) => {
                        this.screen = Screen::Login(Form::password_only(window), issue);
                    }
                    Err(_) => this.screen = Screen::Stopped,
                }
                this.update_labels(window);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn update_labels(&self, window: &Window) {
        if self.remote.is_some() {
            return;
        }
        match self.screen {
            Screen::Login(..) => {}
            Screen::Connect(ref view) => view.expose(window, &self.notice, &self.button),
            Screen::SigningIn | Screen::Restoring | Screen::Blocked(Issue::ClearFailed) => {
                Label::show(window, &[&self.notice, &self.button])
            }
            Screen::Blocked(_) => Label::show(window, &[&self.notice, &self.retry, &self.button]),
            Screen::SigningOut | Screen::Stopped => Label::show(window, &[&self.notice]),
        }
    }

    fn status(&self, issue: Option<Issue>) -> SharedString {
        self.messages.label(match issue {
            None => "ios-local-only",
            Some(Issue::Remote(issue)) => remote::problem_label(issue),
            Some(Issue::Configuration) => "ios-local-invalid",
            Some(Issue::Required) => "flows-login-empty-credentials",
            Some(Issue::Credentials) => "ios-local-invalid-login",
            Some(Issue::RateLimited) => "ios-local-rate-limit",
            Some(Issue::Unavailable) => "ios-local-unavailable",
            Some(Issue::Identity) => "ios-local-identity",
            Some(Issue::LocalSignOut) => "ios-local-cleared",
            Some(Issue::Expired) => "ios-local-expired",
            Some(Issue::VerifyEmail) => "ios-local-verify",
            Some(Issue::Plan) => "ios-local-plan",
            Some(Issue::EligibilityUnavailable) => "ios-local-check",
            Some(Issue::InvalidListing) => "ios-local-invalid-list",
            Some(Issue::Locked) => "ios-local-locked",
            Some(Issue::Storage) => "ios-local-storage",
            Some(Issue::ClearFailed) => "ios-local-clear-failed",
            Some(Issue::SaveFailed) => "ios-local-save-failed",
        })
    }
}

impl Render for Work {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::new(window.appearance());
        if let Some(remote) = &self.remote {
            return self
                .remote_page(remote, &palette, window, cx)
                .into_any_element();
        }
        let style = &palette.card;
        let title = match self.screen {
            Screen::Restoring => self.messages.label("ios-local-restoring"),
            Screen::Blocked(issue) => self.status(Some(issue)),
            Screen::Login(..) => self.messages.label("flows-login-destination"),
            Screen::SigningIn => self.messages.label("flows-login-signing-in"),
            Screen::Connect(ref view) => {
                return self
                    .connect_page(view, &palette, window, cx)
                    .into_any_element();
            }
            Screen::SigningOut => self.messages.label("flows-plan-signing-out"),
            Screen::Stopped if self.account.is_none() => self.messages.label("ios-local-invalid"),
            Screen::Stopped => self.messages.label("ios-local-stopped"),
        };
        let mut card = style.card(palette.wordmark(), title.clone());
        let mut footer = div().text_xs().text_color(rgb(style.muted)).text_center();
        if let Screen::Login(form, issue) = &self.screen {
            let email = self.messages.label("flows-login-email");
            let password = self.messages.label("flows-login-password");
            let identifier = form
                .account
                .frame(&email, palette.input, style.border, style.primary);
            let secret = form
                .password
                .frame(&password, palette.input, style.border, style.primary);
            let submit = palette
                .button(
                    &form.submit,
                    "login-submit",
                    self.messages.label("flows-login-sign-in"),
                    true,
                )
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
            card = style.credentials(
                card,
                (email, identifier),
                (password, secret),
                submit,
                SignInMethod::Password,
            );
            let notice = self.status(*issue);
            footer = footer
                .child(form.notice.marker(&notice))
                .child(gpui::text!(notice));
        } else {
            card = card.child(self.notice.marker(&title));
            if let Screen::Blocked(issue) = self.screen
                && issue != Issue::ClearFailed
            {
                card = card.child(
                    palette
                        .button(
                            &self.retry,
                            "restore",
                            self.messages.label("settings-settings-retry"),
                            true,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.send(Request::Restore, window, cx)
                        })),
                );
            }
            if matches!(
                self.screen,
                Screen::SigningIn | Screen::Restoring | Screen::Blocked(_)
            ) {
                let label = match self.screen {
                    Screen::SigningIn => "flows-store-cancel",
                    Screen::Blocked(Issue::ClearFailed) => "ios-local-retry-out",
                    _ => "settings-account-sign-out",
                };
                card = card.child(
                    palette
                        .button(&self.button, "exit", self.messages.label(label), false)
                        .bg(rgb(palette.pill))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.send(Request::SignOut, window, cx);
                        })),
                );
            }
        }
        palette
            .page(window, card, footer)
            .on_click(cx.listener(|this, _, _, _| {
                if let Screen::Login(form, _) = &this.screen {
                    form.account.dismiss();
                    form.password.dismiss();
                }
            }))
            .into_any_element()
    }
}
