use gpui::{AnyElement, Context, Render, SharedString, Window, div, prelude::*, px, rgb};
use maple_work_ui::{
    SignInMethod,
    ios::{self, Field, Form, Label, Messages, Palette},
};

pub fn run() {
    ios::run(|window, _| Preview {
        messages: Messages::new(include_str!("preview.ftl")),
        form: Form::new(window),
        anonymous: false,
        blocked: false,
    });
}

struct Preview {
    messages: Messages,
    form: Form,
    anonymous: bool,
    blocked: bool,
}

impl Preview {
    fn action(&mut self, action: Action, window: &Window, cx: &mut Context<Self>) {
        self.form.account.clear();
        self.form.password.clear();
        self.blocked = matches!(action, Action::Unavailable);
        if let Action::Anonymous(anonymous) = action {
            self.anonymous = anonymous;
            self.form.show(window, anonymous);
        }
        cx.notify();
    }
}

#[derive(Clone, Copy)]
enum Action {
    Anonymous(bool),
    Unavailable,
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::new(window.appearance());
        let style = &palette.card;
        let button = |metadata: &Label, id: &'static str, label, action| -> AnyElement {
            palette
                .button(metadata, id, label, id == "login-submit")
                .when(id != "login-submit" && id != "guest-cancel", |b| {
                    b.flex_1().bg(rgb(palette.pill))
                })
                .on_click(cx.listener(move |this, _, window, cx| this.action(action, window, cx)))
                .into_any_element()
        };
        let visible = window.fully_visible_bounds();
        // Leave space for the keyboard on smaller iPhones without shrinking
        // the 44-point controls. The scroll container handles further occlusion.
        let compact = visible.size.height < px(480.);
        let card = style
            .card(
                palette.wordmark(),
                self.messages.label("flows-login-destination"),
            )
            .when(compact, |card| card.py_2().gap_1p5());
        let (identifier, method) = if self.anonymous {
            (
                self.messages.label("flows-login-account-id"),
                SignInMethod::Anonymous {
                    explanation: self.messages.label("flows-login-anonymous"),
                    back: button(
                        &self.form.switch,
                        "guest-cancel",
                        self.messages.label("flows-login-back"),
                        Action::Anonymous(false),
                    ),
                },
            )
        } else {
            (
                self.messages.label("flows-login-email"),
                SignInMethod::Email {
                    separator: self.messages.label("flows-login-or"),
                    providers: std::array::from_fn(|index| {
                        let provider = ["GitHub", "Google", "Apple"][index];
                        button(
                            &self.form.providers[index],
                            provider,
                            provider.into(),
                            Action::Unavailable,
                        )
                    }),
                    anonymous: button(
                        &self.form.switch,
                        "login-guest",
                        self.messages.label("flows-login-anon"),
                        Action::Anonymous(true),
                    ),
                },
            )
        };
        let field = |label: SharedString, input: &Field| {
            let frame = input.frame(&label, palette.input, style.border, style.primary);
            (label, frame)
        };
        let card = style.credentials(
            card,
            field(identifier, &self.form.account),
            field(
                self.messages.label("flows-login-password"),
                &self.form.password,
            ),
            button(
                &self.form.submit,
                "login-submit",
                self.messages.label("flows-login-sign-in"),
                Action::Unavailable,
            ),
            method,
        );
        let notice = self.messages.label(if self.blocked {
            "preview-unavailable"
        } else {
            "preview-offline"
        });
        let footer = div()
            .text_xs()
            .text_color(rgb(style.muted))
            .child(self.form.notice.marker(&notice))
            .child(notice);
        palette
            .page(window, card, footer)
            .on_click(cx.listener(|this, _, _, _| {
                this.form.account.dismiss();
                this.form.password.dismiss();
            }))
    }
}
