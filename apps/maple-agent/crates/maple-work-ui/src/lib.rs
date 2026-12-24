//! Maple Work sign-in presentation. The host supplies translated copy,
//! inputs and actions. No account service or credential store lives here.

#[cfg(all(target_os = "ios", target_env = "sim"))]
pub mod ios;

use gpui::{AnyElement, Div, SharedString, div, prelude::*, px, rgb};

/// The part of the current Work theme used by the sign-in card.
pub struct SignInStyle {
    pub surface: u32,
    pub border: u32,
    pub divider: u32,
    pub primary: u32,
    pub secondary: u32,
    pub muted: u32,
}

/// Only the host decides which actions are available or what a tap does.
pub enum SignInMethod {
    Password,
    Email {
        separator: SharedString,
        providers: [AnyElement; 3],
        anonymous: AnyElement,
    },
    Anonymous {
        explanation: SharedString,
        back: AnyElement,
    },
}

impl SignInStyle {
    /// The header also stays visible during desktop OAuth and account recovery.
    pub fn card(&self, wordmark: impl IntoElement, destination: SharedString) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .w(px(380.))
            .max_w_full()
            .p_6()
            .rounded(px(24.))
            .bg(rgb(self.surface))
            .border_1()
            .border_color(rgb(self.border))
            .tab_group()
            .child(div().flex().items_center().child(wordmark))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(self.secondary))
                    .child(destination),
            )
    }

    pub fn credentials(
        &self,
        mut card: Div,
        identifier: (SharedString, impl IntoElement),
        password: (SharedString, impl IntoElement),
        submit: impl IntoElement,
        method: SignInMethod,
    ) -> Div {
        if let SignInMethod::Anonymous { explanation, .. } = &method {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(rgb(self.primary))
                    .child(explanation.clone()),
            );
        }

        card = card
            .child(self.field(identifier.0, identifier.1))
            .child(self.field(password.0, password.1))
            .child(submit);

        match method {
            SignInMethod::Password => card,
            SignInMethod::Anonymous { back, .. } => card.child(back),
            SignInMethod::Email {
                separator,
                providers,
                anonymous,
            } => {
                let rule = || div().h(px(1.)).flex_1().bg(rgb(self.divider));
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(rule())
                        .child(div().text_xs().text_color(rgb(self.muted)).child(separator))
                        .child(rule()),
                )
                .child(div().flex().gap_2().children(providers).child(anonymous))
            }
        }
    }

    fn field(&self, label: SharedString, input: impl IntoElement) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_sm().text_color(rgb(self.secondary)).child(label))
            .child(input)
    }
}
