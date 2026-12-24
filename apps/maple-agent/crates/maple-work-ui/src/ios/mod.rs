//! Common iPhone simulator window, typography and controls.

use std::borrow::Cow;

use crate::SignInStyle;
use fluent_bundle::{FluentArgs, FluentBundle, FluentResource};
use gpui::{
    Context, Div, FontWeight, Role, SharedString, Stateful, Window, WindowAppearance,
    WindowOptions, div, prelude::*, px, rgb, svg,
};
use gpui_platform_ios::{StatusBarContentStyle, ios::set_status_bar_style};
use unic_langid::LanguageIdentifier;

mod native;
pub use native::{Field, Form, Label};

pub fn run<V: Render + 'static>(init: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static) {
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
            cx.new(|cx: &mut Context<V>| {
                update_status_bar(window);
                cx.observe_window_appearance(window, |_, window, cx| {
                    update_status_bar(window);
                    cx.notify();
                })
                .detach();
                init(window, cx)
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

pub struct Messages(FluentBundle<FluentResource>);

impl Messages {
    pub fn new(extra: &str) -> Self {
        let mut messages = FluentBundle::new(vec!["en".parse::<LanguageIdentifier>().unwrap()]);
        messages.set_use_isolating(false);
        for source in [include_str!("../../../../app/locales/en/app.ftl"), extra] {
            let resource = FluentResource::try_new(source.to_owned()).expect("valid Work catalog");
            messages
                .add_resource(resource)
                .expect("distinct message keys");
        }
        Self(messages)
    }

    pub fn label(&self, key: &str) -> SharedString {
        let mut args = FluentArgs::new();
        args.set("url", "Maple Work");
        let pattern = self
            .0
            .get_message(key)
            .and_then(|message| message.value())
            .expect("Work login message");
        self.0
            .format_pattern(pattern, Some(&args), &mut Vec::new())
            .into_owned()
            .into()
    }
}

// Work's Cloud and Graphite colors. No desktop theme manager or preferences
// store is needed in the simulator.
pub struct Palette {
    pub card: SignInStyle,
    pub background: u32,
    pub input: u32,
    pub pill: u32,
}

impl Palette {
    pub fn new(appearance: WindowAppearance) -> Self {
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

    pub fn button(
        &self,
        metadata: &Label,
        id: &'static str,
        label: SharedString,
        primary: bool,
    ) -> Stateful<Div> {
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
            .when(primary, |b| {
                b.w_full()
                    .mt_1()
                    .bg(rgb(0xff9771))
                    .text_color(rgb(0x171717))
            })
            .active(|s| s.opacity(0.7))
            .child(metadata.marker(&label))
            .child(gpui::text!(label))
    }

    pub fn wordmark(&self) -> impl IntoElement + use<> {
        svg()
            .data(include_bytes!(
                "../../../../app/assets/icons/maple-wordmark.svg"
            ))
            .h(px(22.))
            .w(px(22. * 248. / 50.))
            .text_color(rgb(self.card.primary))
    }

    pub fn page(&self, window: &Window, card: Div, footer: impl IntoElement) -> Stateful<Div> {
        let visible = window.fully_visible_bounds();
        let compact = visible.size.height < px(480.);
        div()
            .size_full()
            .bg(rgb(self.background))
            .font_family("Manrope")
            .text_color(rgb(self.card.primary))
            .id("work-ios")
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
                            .child(footer),
                    ),
            )
    }
}
