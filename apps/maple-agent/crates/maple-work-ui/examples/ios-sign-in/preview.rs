use std::borrow::Cow;

use fluent_bundle::{FluentArgs, FluentBundle, FluentResource};
use gpui::{
    AnyElement, Context, FontWeight, Role, SharedString, Window, WindowAppearance, WindowOptions,
    div, prelude::*, px, rgb, svg,
};
use gpui_platform_ios::{StatusBarContentStyle, ios::set_status_bar_style};
use maple_work_ui::{SignInMethod, SignInStyle};
use unic_langid::LanguageIdentifier;

use super::native::{Field, Form, Label};

pub fn run() {
    gpui_platform::application().run(|cx| {
        cx.text_system()
            .add_fonts(vec![
                Cow::Borrowed(include_bytes!(
                    "../../../../app/assets/fonts/Manrope-Regular.ttf"
                )),
                Cow::Borrowed(include_bytes!(
                    "../../../../app/assets/fonts/Manrope-Medium.ttf"
                )),
            ])
            .expect("embedded Work fonts");
        cx.open_window(WindowOptions::default(), |window, cx| {
            cx.new(|cx| {
                update_status_bar(window);
                cx.observe_window_appearance(window, |_, window, cx| {
                    update_status_bar(window);
                    cx.notify();
                })
                .detach();
                Preview::new(window)
            })
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

fn update_status_bar(window: &Window) {
    set_status_bar_style(match window.appearance() {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => StatusBarContentStyle::Light,
        _ => StatusBarContentStyle::Dark,
    });
}

struct Preview {
    messages: FluentBundle<FluentResource>,
    form: Form,
    anonymous: bool,
    blocked: bool,
}

impl Preview {
    fn new(window: &Window) -> Self {
        let mut messages = FluentBundle::new(vec!["en".parse::<LanguageIdentifier>().unwrap()]);
        messages.set_use_isolating(false);
        for source in [
            include_str!("../../../../app/locales/en/app.ftl"),
            include_str!("preview.ftl"),
        ] {
            let resource = FluentResource::try_new(source.to_owned()).expect("valid Work catalog");
            messages
                .add_resource(resource)
                .expect("distinct message keys");
        }
        Self {
            messages,
            form: Form::new(window),
            anonymous: false,
            blocked: false,
        }
    }

    fn label(&self, key: &str) -> SharedString {
        let mut args = FluentArgs::new();
        args.set("url", "Maple Work");
        let pattern = self
            .messages
            .get_message(key)
            .and_then(|message| message.value())
            .expect("Work login message");
        self.messages
            .format_pattern(pattern, Some(&args), &mut Vec::new())
            .into_owned()
            .into()
    }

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

// Work's Cloud and Graphite colors. No desktop theme manager or preferences
// store is needed in the simulator.
struct Palette {
    card: SignInStyle,
    background: u32,
    input: u32,
    pill: u32,
}

impl Palette {
    fn new(appearance: WindowAppearance) -> Self {
        if matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ) {
            Self {
                card: SignInStyle {
                    surface: 0x27272e,
                    border: 0x3a3a44,
                    divider: 0x2c2c34,
                    primary: 0xd1d2dc,
                    secondary: 0xbabccb,
                    muted: 0x9c9dab,
                },
                background: 0x18181c,
                input: 0x1c1c22,
                pill: 0x32323a,
            }
        } else {
            Self {
                card: SignInStyle {
                    surface: 0xffffff,
                    border: 0xe8e8ed,
                    divider: 0xf1f1f4,
                    primary: 0x171717,
                    secondary: 0x525252,
                    muted: 0x6b6b6b,
                },
                background: 0xffffff,
                input: 0xffffff,
                pill: 0xe8e8ed,
            }
        }
    }

    fn button(
        &self,
        metadata: &Label,
        id: &'static str,
        label: SharedString,
        action: Action,
        cx: &mut Context<Preview>,
    ) -> AnyElement {
        let submit = id == "login-submit";
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .flex()
            .items_center()
            .justify_center()
            .h(px(44.))
            .rounded_full()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .when(submit, |b| {
                b.w_full()
                    .mt_1()
                    .bg(rgb(0xff9771))
                    .text_color(rgb(0x171717))
            })
            .when(!submit && id != "guest-cancel", |b| {
                b.flex_1().bg(rgb(self.pill))
            })
            .active(|s| s.opacity(0.7))
            .on_click(cx.listener(move |this, _, window, cx| this.action(action, window, cx)))
            .child(metadata.marker(&label))
            .child(gpui::text!(label))
            .into_any_element()
    }
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::new(window.appearance());
        let style = &palette.card;
        let mark = svg()
            .data(include_bytes!(
                "../../../../app/assets/icons/maple-wordmark.svg"
            ))
            .h(px(22.))
            .w(px(22. * 248. / 50.))
            .text_color(rgb(style.primary));
        let visible = window.fully_visible_bounds();
        // Leave space for the keyboard on smaller iPhones without shrinking
        // the 44-point controls. The scroll container handles further occlusion.
        let compact = visible.size.height < px(480.);
        let card = style
            .card(mark, self.label("flows-login-destination"))
            .when(compact, |card| card.py_2().gap_1p5());
        let (identifier, method) = if self.anonymous {
            (
                self.label("flows-login-account-id"),
                SignInMethod::Anonymous {
                    explanation: self.label("flows-login-anonymous"),
                    back: palette.button(
                        &self.form.switch,
                        "guest-cancel",
                        self.label("flows-login-back"),
                        Action::Anonymous(false),
                        cx,
                    ),
                },
            )
        } else {
            (
                self.label("flows-login-email"),
                SignInMethod::Email {
                    separator: self.label("flows-login-or"),
                    providers: std::array::from_fn(|index| {
                        let provider = ["GitHub", "Google", "Apple"][index];
                        palette.button(
                            &self.form.providers[index],
                            provider,
                            provider.into(),
                            Action::Unavailable,
                            cx,
                        )
                    }),
                    anonymous: palette.button(
                        &self.form.switch,
                        "login-guest",
                        self.label("flows-login-anon"),
                        Action::Anonymous(true),
                        cx,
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
            field(self.label("flows-login-password"), &self.form.password),
            palette.button(
                &self.form.submit,
                "login-submit",
                self.label("flows-login-sign-in"),
                Action::Unavailable,
                cx,
            ),
            method,
        );
        let notice = self.label(if self.blocked {
            "preview-unavailable"
        } else {
            "preview-offline"
        });
        div()
            .size_full()
            .bg(rgb(palette.background))
            .font_family("Manrope")
            .text_color(rgb(style.primary))
            .id("preview")
            .on_click(cx.listener(|this, _, _, _| {
                this.form.account.dismiss();
                this.form.password.dismiss();
            }))
            .child(
                div()
                    .absolute()
                    .left(visible.origin.x)
                    .top(visible.origin.y)
                    .w(visible.size.width)
                    .h(visible.size.height)
                    .id("visible-content")
                    .overflow_y_scroll()
                    .child(
                        div()
                            .min_h_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .p_3()
                            .gap_3()
                            .when(compact, |content| content.py_1().gap_1())
                            .child(card.flex_none())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(style.muted))
                                    .child(self.form.notice.marker(&notice))
                                    .child(notice),
                            ),
                    ),
            )
    }
}
