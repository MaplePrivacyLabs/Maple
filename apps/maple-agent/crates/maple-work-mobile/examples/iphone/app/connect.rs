use std::time::Duration;

use gpui::{Context, Div, FontWeight, SharedString, Window, div, prelude::*, px, rgb, svg};
use maple_work_mobile::{AccountInfo, Computer, Issue, Request, remote::PairState};
use maple_work_ui::ios::{Label, Palette};

use super::{Screen, Work, remote::SessionDrafts};

enum Results {
    Ready,
    Searching,
    Listed(Vec<Computer>),
    Failed(Issue),
}

pub(super) struct Discovery {
    pub(super) drafts: SessionDrafts,
    info: AccountInfo,
    reveal: bool,
    results: Results,
    details: Label,
    action: Label,
    account: Label,
    email: Label,
    rows: Vec<Label>,
}

impl Discovery {
    pub fn new(info: AccountInfo, window: &Window) -> Self {
        Self {
            drafts: SessionDrafts::default(),
            info,
            reveal: false,
            results: Results::Ready,
            details: Label::text(window),
            action: Label::button(window),
            account: Label::button(window),
            email: Label::text(window),
            rows: Vec::new(),
        }
    }

    pub fn begin(&mut self) -> bool {
        if matches!(self.results, Results::Searching) {
            return false;
        }
        self.results = Results::Searching;
        self.rows.clear();
        true
    }

    pub fn finish(&mut self, result: Result<Vec<Computer>, Issue>, window: &Window) {
        self.results = match result {
            Ok(computers) => Results::Listed(computers),
            Err(issue) => Results::Failed(issue),
        };
        self.prune(window);
    }

    fn prune(&mut self, window: &Window) {
        if let Results::Listed(rows) = &mut self.results {
            rows.retain(|row| row.state != PairState::New || !row.remaining().is_zero());
            self.rows = rows.iter().map(|_| Label::button(window)).collect();
        }
    }

    fn next_expiry(&self) -> Option<Duration> {
        match &self.results {
            Results::Listed(list) => list
                .iter()
                .map(Computer::remaining)
                .filter(|d| !d.is_zero())
                .min(),
            _ => None,
        }
    }

    pub fn expose(&self, window: &Window, heading: &Label, sign_out: &Label) {
        let mut elements = vec![heading, &self.details];
        elements.extend(&self.rows);
        if !matches!(self.results, Results::Searching) {
            elements.push(&self.action);
        }
        if self.reveal {
            elements.push(&self.email);
        }
        if self.info.email.is_some() {
            elements.push(&self.account);
        }
        elements.push(sign_out);
        Label::show(window, &elements);
    }
}

impl Work {
    pub(super) fn schedule_expiry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Screen::Connect(view) = &self.screen else {
            return;
        };
        let Some(delay) = view.next_expiry() else {
            return;
        };
        let generation = self.generation;
        self.expiry = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                if let Screen::Connect(view) = &mut this.screen {
                    view.prune(window);
                    this.update_labels(window);
                    this.schedule_expiry(window, cx);
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn connect_page(
        &self,
        view: &Discovery,
        palette: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let style = &palette.card;
        let label = |key| self.messages.label(key);
        let title = label("ios-local-connect");
        let (summary, explanation, action) = match &view.results {
            Results::Ready => (
                None,
                label("ios-local-setup"),
                Some("settings-remote-find-computers"),
            ),
            Results::Searching => (None, label("settings-remote-finding-computers"), None),
            Results::Listed(items) if items.is_empty() => (
                Some(label("ios-local-empty")),
                label("ios-local-setup"),
                Some("settings-remote-search-again"),
            ),
            Results::Listed(_) => (
                Some(label("ios-local-result")),
                label("ios-local-pairing"),
                Some("settings-remote-refresh-devices"),
            ),
            Results::Failed(issue) => (
                None,
                self.status(Some(*issue)),
                Some("settings-settings-retry"),
            ),
        };

        let heading = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.notice.marker(&title))
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::MEDIUM)
                    .child(gpui::text!(title)),
            );
        let details: SharedString = match &summary {
            Some(summary) => format!("{summary}. {explanation}").into(),
            None => explanation.clone(),
        };
        let mut block = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(view.details.marker(&details))
            .when_some(summary, |block, text| {
                block.child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::MEDIUM)
                        .child(gpui::text!(text)),
                )
            });
        if let Results::Listed(items) = &view.results {
            for (n, (item, metadata)) in items.iter().zip(&view.rows).enumerate() {
                let mut peer = item.clone();
                if peer.name.is_empty() {
                    peer.name = label("ios-host-saved").to_string();
                }
                let badge = if peer.remaining().is_zero() {
                    label("ios-host-manage")
                } else {
                    label(match item.state {
                        PairState::New => "ios-host-pair",
                        PairState::Paired => "ios-host-open",
                        PairState::Pending => "ios-host-finish",
                    })
                };
                let suffix = item.suffix(items).to_owned();
                block = block.child(
                    computer_row(palette, &peer, &suffix, metadata, badge)
                        .id(("host", n))
                        .active(|el| el.opacity(0.65))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_host(&peer, suffix.clone(), window, cx)
                        })),
                );
            }
        }
        block = block.child(
            div()
                .text_sm()
                .line_height(px(21.))
                .text_color(rgb(style.secondary))
                .child(gpui::text!(explanation)),
        );

        let mut card = div()
            .flex()
            .flex_col()
            .gap_4()
            .w(px(380.))
            .max_w_full()
            .p_6()
            .rounded(px(24.))
            .bg(rgb(style.surface))
            .border_1()
            .border_color(rgb(style.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(palette.wordmark())
                    .child(
                        div()
                            .rounded_full()
                            .px_3()
                            .py_1()
                            .bg(rgb(palette.pill))
                            .text_xs()
                            .text_color(rgb(style.secondary))
                            .child(gpui::text!(label(if self.dev {
                                "ios-dev-label"
                            } else {
                                "ios-local-label"
                            }))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .mt_3()
                    .when(view.rows.is_empty(), |header| {
                        header.child(monitor(34.).text_color(rgb(style.primary)))
                    })
                    .child(heading),
            )
            .child(block);
        if let Some(action) = action {
            card = card.child(
                palette
                    .button(&view.action, "discover", label(action), true)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.send(Request::Discover, window, cx);
                    })),
            );
        }

        let mut controls = div().flex().items_center().justify_center().gap_3();
        if view.info.email.is_some() {
            let key = if view.reveal {
                "ios-local-hide"
            } else {
                "ios-local-show"
            };
            controls = controls.child(
                palette
                    .button(&view.account, "account", label(key), false)
                    .px_3()
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Screen::Connect(view) = &mut this.screen {
                            view.reveal = !view.reveal;
                            this.update_labels(window);
                            cx.notify();
                        }
                    })),
            );
        }
        controls = controls.child(
            palette
                .button(
                    &self.button,
                    "sign-out",
                    label("settings-account-sign-out"),
                    false,
                )
                .px_3()
                .on_click(
                    cx.listener(|this, _, window, cx| this.send(Request::SignOut, window, cx)),
                ),
        );
        let mut footer = div()
            .w(px(380.))
            .max_w_full()
            .flex()
            .flex_col()
            .items_center()
            .text_color(rgb(style.secondary));
        if view.reveal
            && let Some(email) = &view.info.email
        {
            footer = footer.child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_sm()
                    .child(view.email.marker(email))
                    .child(email.clone()),
            );
        }
        palette.page(window, card, footer.child(controls))
    }
}

fn monitor(size: f32) -> gpui::Svg {
    svg()
        .data(include_bytes!(
            "../../../../../app/assets/icons/monitor.svg"
        ))
        .size(px(size))
}

fn computer_row(
    palette: &Palette,
    item: &Computer,
    suffix: &str,
    metadata: &Label,
    badge: SharedString,
) -> Div {
    let id = format!("{badge} {} · {suffix}", item.name);
    div()
        .flex()
        .items_center()
        .gap_3()
        .rounded(px(14.))
        .p_3()
        .bg(rgb(palette.input))
        .border_1()
        .border_color(rgb(palette.card.border))
        .child(metadata.marker(&id))
        .child(
            monitor(24.)
                .text_color(rgb(palette.card.secondary))
                .flex_none(),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .flex_1()
                .gap_1()
                .child(div().text_sm().truncate().child(item.name.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.card.muted))
                        .child(suffix.to_owned()),
                ),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0x171717))
                .bg(rgb(0xff9771))
                .rounded_full()
                .px_3()
                .py_1()
                .child(gpui::text!(badge)),
        )
}
