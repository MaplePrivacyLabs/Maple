mod chat;
mod details;
mod projects;
mod review;

use super::{controls::Press, *};
use gpui::{Div, FontWeight, IntoElement, Role, SharedString, Stateful, div, prelude::*, rgb, svg};
use maple_work_ui::ios::{Label, Palette};
use std::cell::{Cell, RefCell};

const ACCENT: u32 = 0xff9771;
const INK: u32 = 0x171717;

macro_rules! icon {
    ($name:literal,$size:expr) => {
        svg()
            .data(include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../app/assets/icons/",
                $name,
                ".svg"
            )))
            .size(px($size))
            .flex_none()
    };
}
use icon;

// UIKit may query a control between two GPUI frames. A fresh accessibility
// element has no bounds until paint. Keep the element across token updates
// and number controls separately from the growing transcript.
#[derive(Default)]
pub(super) struct Elements {
    text: RefCell<Vec<Label>>,
    buttons: RefCell<Vec<Label>>,
}

fn reuse(pool: &RefCell<Vec<Label>>, index: &Cell<usize>, make: impl FnOnce() -> Label) -> Label {
    let i = index.get();
    let mut items = pool.borrow_mut();
    if i == items.len() {
        items.push(make());
    }
    index.set(i + 1);
    items[i].clone()
}

struct View<'a, 'cx> {
    app: &'a Work,
    remote: &'a Remote,
    palette: &'a Palette,
    window: &'a Window,
    cx: &'a Context<'cx, Work>,
    labels: RefCell<Vec<Label>>,
    input: Cell<Option<usize>>,
    text_index: Cell<usize>,
    button_index: Cell<usize>,
}

impl Work {
    pub(in super::super) fn remote_page(
        &self,
        remote: &Remote,
        palette: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let view = View {
            app: self,
            remote,
            palette,
            window,
            cx,
            labels: RefCell::new(Vec::new()),
            input: Cell::new(None),
            text_index: Cell::new(0),
            button_index: Cell::new(0),
        };
        let body = match (&remote.pane, remote.snapshot.as_ref()) {
            (Pane::Work, Some(state)) => match &state.page {
                Page::Projects(groups) => view.projects(state, groups),
                Page::Chat(detail) => view.chat(state, detail),
            },
            (Pane::Modes | Pane::ConfirmFull, Some(state)) => view.modes(state),
            (Pane::Models { target, models }, _) => view.models(target, models),
            (Pane::Details(info), Some(state)) => view.details(state, info.as_deref()),
            (Pane::Review(review), Some(state)) => view.review(state, review),
            (Pane::Queue, Some(state)) => view.queue(state),
            (Pane::History { page, rows, list }, Some(state)) => {
                view.history(state, page, rows, list)
            }
            _ => view.host(),
        };
        view.expose();
        let visible = window.fully_visible_bounds();
        div()
            .size_full()
            .bg(rgb(palette.background))
            .font_family("Manrope")
            .text_color(rgb(palette.card.primary))
            .child(
                div()
                    .absolute()
                    .left(visible.origin.x)
                    .top(visible.origin.y)
                    .w(visible.size.width)
                    .h(visible.size.height)
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(body.max_w(px(720.))),
            )
    }
}

impl View<'_, '_> {
    fn label(&self, key: &str) -> SharedString {
        self.app.messages.label(key)
    }

    fn expose(&self) {
        self.remote
            .accessible
            .text
            .borrow_mut()
            .truncate(self.text_index.get());
        self.remote
            .accessible
            .buttons
            .borrow_mut()
            .truncate(self.button_index.get());
        let labels = self.labels.borrow();
        let order = labels.iter().collect::<Vec<_>>();
        if let Some(field) = &self.remote.field
            && let Some(split) = self.input.get()
        {
            let (before, after) = order.split_at(split);
            field.show(self.window, before, after);
        } else {
            Label::show(self.window, &order);
        }
    }

    fn field(&self, key: &str) -> Div {
        let p = self.palette;
        let Some(field) = &self.remote.field else {
            return div();
        };
        self.input.set(Some(self.labels.borrow().len()));
        div().flex_1().min_w_0().child(field.frame(
            &self.label(key),
            p.input,
            p.card.border,
            p.card.primary,
        ))
    }

    fn text(&self, text: impl Into<SharedString>) -> Div {
        let label = reuse(&self.remote.accessible.text, &self.text_index, || {
            Label::text(self.window)
        });
        let text = text.into();
        let node = div().child(label.marker(&text)).child(gpui::text!(text));
        self.labels.borrow_mut().push(label);
        node
    }

    fn action(
        &self,
        element: Div,
        label: impl Into<SharedString>,
        command: Press,
    ) -> Stateful<Div> {
        let label = label.into();
        let index = self.button_index.get();
        let button = reuse(&self.remote.accessible.buttons, &self.button_index, || {
            Label::button(self.window)
        });
        let element = element
            .id(("remote-action", index))
            .role(Role::Button)
            .aria_label(label.clone())
            .min_h(px(44.))
            .min_w(px(44.))
            .flex_none()
            .active(|s| s.opacity(0.65))
            .child(button.marker(&label));
        self.labels.borrow_mut().push(button);
        let generation = self.app.generation;
        element.on_click(self.cx.listener(move |this, _, window, cx| {
            if generation == this.generation {
                this.press(command.clone(), window, cx);
            }
        }))
    }

    fn button(&self, key: &str, command: Press, primary: bool) -> Stateful<Div> {
        let label = self.label(key);
        self.action(
            div()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .px_4()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .bg(rgb(if primary { ACCENT } else { self.palette.pill }))
                .when(primary, |b| b.text_color(rgb(INK)))
                .child(gpui::text!(label.clone())),
            label,
            command,
        )
    }

    fn page(&self) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_hidden()
    }

    fn scroll(&self, id: &'static str) -> Stateful<Div> {
        div()
            .id(id)
            .min_h_0()
            .flex_1()
            .w_full()
            .overflow_y_scroll()
            .px_4()
            .py_3()
    }

    fn stack(&self) -> Div {
        div().flex().flex_col().gap_3().pb_3()
    }

    fn card(&self) -> Div {
        let p = self.palette;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .rounded(px(20.))
            .p_4()
            .bg(rgb(p.card.surface))
            .border_1()
            .border_color(rgb(p.card.border))
    }

    fn hint(&self, key: &str) -> Div {
        self.text(self.label(key))
            .text_sm()
            .text_color(rgb(self.palette.card.secondary))
            .line_height(px(21.))
    }

    fn alert(&self) -> Option<Div> {
        self.remote.issue.map(|issue| {
            self.text(self.app.status(Some(issue)))
                .text_sm()
                .line_height(px(20.))
                .bg(rgb(self.palette.pill))
                .p_3()
                .rounded(px(14.))
        })
    }

    fn back(&self, key: &str, press: Press) -> Stateful<Div> {
        self.action(
            div()
                .flex()
                .items_center()
                .gap_1()
                .pr_2()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(icon!("arrow-left", 18.).text_color(rgb(self.palette.card.secondary)))
                .child(gpui::text!(self.label(key))),
            self.label(key),
            press,
        )
    }

    fn bar(&self) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .justify_between()
            .flex_none()
            .px_4()
            .py_1()
            .border_b_1()
            .border_color(rgb(self.palette.card.divider))
    }

    fn refresh(&self) -> Stateful<Div> {
        self.action(
            div()
                .flex()
                .items_center()
                .justify_center()
                .child(icon!("rotate-cw", 17.).text_color(rgb(self.palette.card.secondary))),
            self.label("settings-refresh"),
            Press::Refresh,
        )
    }

    fn heading(&self, key: &str) -> Div {
        self.text(self.label(key))
            .text_xl()
            .font_weight(FontWeight::SEMIBOLD)
    }

    fn host_name(&self) -> Div {
        self.text(format!(
            "{}  ·  {}",
            self.remote.peer.name, self.remote.suffix
        ))
        .text_sm()
        .truncate()
        .text_color(rgb(self.palette.card.secondary))
    }

    fn host(&self) -> Div {
        let r = self.remote;
        let mut content = self
            .card()
            .child(self.palette.wordmark())
            .child(self.heading(match r.pane {
                Pane::Pair => "ios-host-code-title",
                Pane::Forget => "ios-host-forget-title",
                Pane::Lost => "ios-host-lost",
                _ if r.busy == Wait::Leaving => "ios-host-leaving",
                _ => "ios-host-opening",
            }))
            .child(self.host_name());
        if let Some(alert) = self.alert() {
            content = content.child(alert);
        }
        match r.pane {
            Pane::Pair => {
                content = content
                    .child(self.hint("ios-host-code-help"))
                    .child(div().flex().child(self.field("ios-host-code")))
                    .child(self.button("ios-host-pair", Press::Pair, true))
            }
            Pane::Forget => {
                content = content
                    .child(self.hint("ios-host-forget-help"))
                    .child(self.button("ios-host-forget", Press::ConfirmForget, true))
                    .child(self.button("settings-settings-cancel", Press::Back, false))
            }
            Pane::Lost if r.peer.state != PairState::New => {
                content = content
                    .child(self.button("settings-settings-retry", Press::Retry, true))
                    .child(self.button("ios-host-forget", Press::Forget, false));
            }
            _ => {}
        }
        self.page().child(
            self.scroll("host-detail").child(
                div()
                    .min_h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(content.w(px(380.)).max_w_full().flex_none().p_6())
                    .child(self.back("ios-host-computers", Press::Computers)),
            ),
        )
    }
}

fn mode(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Auto => "chat-mode-auto",
        PermissionMode::ReadOnly => "chat-mode-read-only",
        PermissionMode::FullAccess => "chat-mode-full-access",
    }
}
