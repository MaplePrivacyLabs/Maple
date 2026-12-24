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
    ios::run(move |window, _| {
        let account = profile.and_then(Account::start);
        let mut app = Work {
            messages: Messages::new(include_str!("local.ftl")),
            notice: Label::text(window),
            button: Label::button(window),
            screen: Screen::Stopped,
            account: account.ok(),
            task: None,
            generation: 0,
        };
        if app.account.is_some() {
            app.screen = Screen::Login(Form::password_only(window), None);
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
    screen: Screen,
    account: Option<Account>,
    task: Option<Task<()>>,
    generation: u64,
}

enum Screen {
    Login(Form, Option<Issue>),
    SigningIn,
    SignedIn,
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
        self.screen = match request {
            Request::SignIn(_) => Screen::SigningIn,
            Request::SignOut => Screen::SigningOut,
        };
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
                this.screen = match result {
                    Ok(Reply::SignedIn) => Screen::SignedIn,
                    Ok(Reply::SignedOut(issue)) => {
                        Screen::Login(Form::password_only(window), issue)
                    }
                    Err(_) => Screen::Stopped,
                };
                this.update_labels(window);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn update_labels(&self, window: &Window) {
        match self.screen {
            Screen::Login(..) => {}
            Screen::SigningIn | Screen::SignedIn => {
                Label::show(window, &[&self.notice, &self.button])
            }
            Screen::SigningOut | Screen::Stopped => Label::show(window, &[&self.notice]),
        }
    }

    fn status(&self, issue: Option<Issue>) -> SharedString {
        self.messages.label(match issue {
            None => "ios-local-only",
            Some(Issue::Configuration) => "ios-local-invalid",
            Some(Issue::Required) => "flows-login-empty-credentials",
            Some(Issue::Credentials) => "ios-local-invalid-login",
            Some(Issue::RateLimited) => "ios-local-rate-limit",
            Some(Issue::Unavailable) => "ios-local-unavailable",
            Some(Issue::Identity) => "ios-local-identity",
            Some(Issue::LocalSignOut) => "ios-local-cleared",
        })
    }
}

impl Render for Work {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::new(window.appearance());
        let style = &palette.card;
        let title = self.messages.label(match self.screen {
            Screen::Login(..) => "flows-login-destination",
            Screen::SigningIn => "flows-login-signing-in",
            Screen::SignedIn => "ios-local-signed-in",
            Screen::SigningOut => "flows-plan-signing-out",
            Screen::Stopped if self.account.is_none() => "ios-local-invalid",
            Screen::Stopped => "ios-local-stopped",
        });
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
            if matches!(self.screen, Screen::SigningIn | Screen::SignedIn) {
                let label = if matches!(self.screen, Screen::SigningIn) {
                    "flows-store-cancel"
                } else {
                    "settings-account-sign-out"
                };
                card = card.child(
                    palette
                        .button(&self.button, "exit", self.messages.label(label), false)
                        .bg(rgb(palette.pill))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if matches!(this.screen, Screen::SigningIn | Screen::SignedIn) {
                                this.send(Request::SignOut, window, cx);
                            }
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
    }
}
