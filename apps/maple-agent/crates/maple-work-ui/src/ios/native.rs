//! GPUI owns the layout. UIKit owns text entry, the software keyboard
//! and secure entry.

use std::ptr::NonNull;

use block2::{RcBlock, StackBlock};
use gpui::{Bounds, Pixels, Window, canvas, div, prelude::*, px, rgb};
use objc2::rc::Weak;
use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained, runtime::AnyObject};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSString};
use objc2_ui_kit::{
    NSObjectUIAccessibility, NSObjectUIAccessibilityContainer, UIAccessibilityElement,
    UIAccessibilityIdentification, UIAccessibilityTraitButton, UIAccessibilityTraitStaticText,
    UIAction, UIColor, UIControlEvents, UIKeyInput, UIKeyboardType, UIReturnKeyType,
    UITextAutocapitalizationType, UITextAutocorrectionType, UITextField, UITextInput,
    UITextInputTraits, UITextSmartDashesType, UITextSmartQuotesType, UITextSpellCheckingType,
    UIView,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

// GPUI logical pixels and UIKit points share a coordinate system.
fn rect(bounds: Bounds<Pixels>) -> CGRect {
    CGRect::new(
        CGPoint::new(bounds.origin.x.into(), bounds.origin.y.into()),
        CGSize::new(bounds.size.width.into(), bounds.size.height.into()),
    )
}

fn with_host<T>(window: &Window, f: impl FnOnce(&UIView) -> T) -> T {
    let _mtm = MainThreadMarker::new().expect("GPUI renders on the main thread");
    let handle = HasWindowHandle::window_handle(window).expect("live GPUI window");
    let RawWindowHandle::UiKit(host) = handle.as_raw() else {
        unreachable!("iOS simulator requires UIKit");
    };
    // SAFETY: UiKitWindowHandle guarantees a UIView. Borrow it only while
    // the GPUI window handle is live, here on the UIKit main thread.
    let view = unsafe { host.ui_view.cast::<UIView>().as_ref() };
    f(view)
}

/// This GPUI revision does not expose its button roles to UIKit. Publish
/// metadata at the painted bounds without adding views that intercept taps.
#[derive(Clone)]
pub struct Label(Retained<UIAccessibilityElement>);

impl Label {
    fn new(view: &UIView, button: bool) -> Self {
        // SAFETY: UIView implements UIAccessibilityContainer. UIKit provides
        // the immutable accessibility traits for buttons and static text.
        let element = unsafe {
            let element = UIAccessibilityElement::initWithAccessibilityContainer(
                UIAccessibilityElement::alloc(view.mtm()),
                view,
            );
            element.setAccessibilityTraits(if button {
                UIAccessibilityTraitButton
            } else {
                UIAccessibilityTraitStaticText
            });
            element
        };
        element.setIsAccessibilityElement(true);
        Self(element)
    }

    pub fn text(window: &Window) -> Self {
        with_host(window, |view| Self::new(view, false))
    }

    pub fn button(window: &Window) -> Self {
        with_host(window, |view| Self::new(view, true))
    }

    pub fn show(window: &Window, visible: &[&Self]) {
        let elements = visible
            .iter()
            .map(|label| &*label.0 as &AnyObject)
            .collect::<Vec<_>>();
        set_accessibility(window, &elements);
    }

    pub fn marker(&self, text: &str) -> impl IntoElement + use<> {
        let element = self.0.clone();
        element.setAccessibilityLabel(Some(&NSString::from_str(text)));
        canvas(
            |_, _, _| (),
            move |bounds, (), _, _| {
                element.setAccessibilityFrameInContainerSpace(rect(bounds));
            },
        )
        .absolute()
        .inset_0()
    }
}

pub struct Form {
    pub account: Field,
    pub password: Field,
    pub submit: Label,
    pub providers: [Label; 3],
    pub switch: Label,
    pub notice: Label,
}

impl Form {
    pub fn new(window: &Window) -> Self {
        let form = with_host(window, |view| Self {
            account: Field::new(view, Purpose::Account),
            password: Field::new(view, Purpose::Password),
            submit: Label::new(view, true),
            providers: std::array::from_fn(|_| Label::new(view, true)),
            switch: Label::new(view, true),
            notice: Label::new(view, false),
        });
        form.account.on_return(Some(&form.password));
        form.show(window, false);
        form
    }

    pub fn password_only(window: &Window) -> Self {
        let form = Self::new(window);
        set_accessibility(
            window,
            &[
                &form.account.0,
                &form.password.0,
                &form.submit.0,
                &form.notice.0,
            ],
        );
        form
    }

    pub fn show(&self, window: &Window, anonymous: bool) {
        self.account.email_keyboard(!anonymous);
        let mut elements: Vec<&AnyObject> = vec![&self.account.0, &self.password.0, &self.submit.0];
        if !anonymous {
            for provider in &self.providers {
                elements.push(&provider.0);
            }
        }
        elements.push(&self.switch.0);
        elements.push(&self.notice.0);
        set_accessibility(window, &elements);
    }
}

fn set_accessibility(window: &Window, elements: &[&AnyObject]) {
    // SAFETY: The list contains only native fields and accessibility
    // elements belonging to this UIView. The array retains its members.
    with_host(window, |view| unsafe {
        view.setAccessibilityElements(Some(&NSArray::from_slice(elements)), view.mtm());
    });
}

#[derive(PartialEq, Eq)]
enum Purpose {
    Account,
    Password,
    PairingCode,
    Composer,
}

/// Keep one field for the lifetime of its screen. UIKit owns the text,
/// selection and marked input across GPUI repaints.
pub struct Field(Retained<UITextField>, Purpose);

impl Field {
    pub fn pairing_code(window: &Window) -> Self {
        with_host(window, |view| Self::new(view, Purpose::PairingCode))
    }

    pub fn composer(window: &Window) -> Self {
        with_host(window, |view| Self::new(view, Purpose::Composer))
    }

    fn new(view: &UIView, purpose: Purpose) -> Self {
        let mtm = view.mtm();
        let field = UITextField::new(mtm);
        let id = match purpose {
            Purpose::Account => "login-identifier",
            Purpose::Password => "login-password",
            Purpose::PairingCode => "pairing-code",
            Purpose::Composer => "message-composer",
        };
        field.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
        field.setSecureTextEntry(matches!(purpose, Purpose::Password | Purpose::PairingCode));
        if purpose == Purpose::PairingCode {
            field.setKeyboardType(UIKeyboardType::ASCIICapable);
            field.setAutocapitalizationType(UITextAutocapitalizationType::AllCharacters);
        } else {
            field.setAutocapitalizationType(UITextAutocapitalizationType::None);
        }
        if matches!(purpose, Purpose::PairingCode | Purpose::Composer) {
            field.setSmartDashesType(UITextSmartDashesType::No);
            field.setSmartQuotesType(UITextSmartQuotesType::No);
        }
        field.setAutocorrectionType(UITextAutocorrectionType::No);
        field.setSpellCheckingType(UITextSpellCheckingType::No);
        field.setReturnKeyType(if purpose == Purpose::Account {
            UIReturnKeyType::Next
        } else {
            UIReturnKeyType::Done
        });

        view.addSubview(&field);
        let input = Self(field, purpose);
        if input.1 != Purpose::Account {
            input.on_return(None);
        }
        input
    }

    // Next moves to the password. Done dismisses without submitting.
    fn on_return(&self, next: Option<&Self>) {
        // UIControl retains the action, so keep the captured field weak.
        let target = Weak::new(&*next.unwrap_or(self).0);
        let advance = next.is_some();
        let handler = RcBlock::new(move |_: NonNull<UIAction>| {
            if let Some(target) = target.load() {
                if advance {
                    target.becomeFirstResponder();
                } else {
                    target.resignFirstResponder();
                }
            }
        });
        // SAFETY: UIKit copies this correctly typed block before it returns.
        let action =
            unsafe { UIAction::actionWithHandler(RcBlock::as_ptr(&handler), self.0.mtm()) };
        self.0
            .addAction_forControlEvents(&action, UIControlEvents::EditingDidEndOnExit);
    }

    /// Publish a single-field screen in its visual reading order.
    pub fn show(&self, window: &Window, before: &[&Label], after: &[&Label]) {
        let mut elements = Vec::with_capacity(before.len() + 1 + after.len());
        elements.extend(before.iter().map(|label| &*label.0 as &AnyObject));
        elements.push(&self.0);
        elements.extend(after.iter().map(|label| &*label.0 as &AnyObject));
        set_accessibility(window, &elements);
    }

    fn email_keyboard(&self, email: bool) {
        self.0.setKeyboardType(if email {
            UIKeyboardType::EmailAddress
        } else {
            UIKeyboardType::Default
        });
    }

    pub fn dismiss(&self) {
        self.0.resignFirstResponder();
    }

    /// Explicit button taps commit any marked input before reading the field.
    pub fn take(&self) -> String {
        if self.0.markedTextRange().is_some() {
            self.0.unmarkText();
        }
        self.dismiss();
        let mut text = self.0.text().map(|v| v.to_string()).unwrap_or_default();
        self.0.setText(None);
        if self.1 == Purpose::PairingCode {
            // Pasted codes and hardware keyboards can bypass autocapitalization.
            // Keep the optional hyphen for the shared pairing parser.
            text.make_ascii_uppercase();
        }
        text
    }

    /// Restore after review or validation, without overwriting newer edits.
    pub fn restore_draft(&self, text: &str) {
        if self.1 == Purpose::Composer && !self.0.hasText() {
            self.0.setText(Some(&NSString::from_str(text)));
        }
    }

    pub fn clear(&self) {
        self.dismiss();
        self.0.setText(None);
    }

    pub fn frame(
        &self,
        label: &str,
        background: u32,
        border: u32,
        foreground: u32,
    ) -> impl IntoElement + use<> {
        let field = self.0.clone();
        let mtm = field.mtm();
        let label = NSString::from_str(label);
        field.setAccessibilityLabel(Some(&label), mtm);
        if matches!(self.1, Purpose::Composer | Purpose::PairingCode) {
            field.setPlaceholder(Some(&label));
        }
        let component = |shift: u32| f64::from((foreground >> shift) & 0xff) / 255.;
        field.setTextColor(Some(&UIColor::colorWithRed_green_blue_alpha(
            component(16),
            component(8),
            component(0),
            1.,
        )));
        div()
            .px_3()
            .rounded(px(12.))
            .bg(rgb(background))
            .border_1()
            .border_color(rgb(border))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), _, _| {
                        // Keyboard notifications can carry a UIKit animation
                        // transaction. Match the GPUI frame on this paint.
                        UIView::performWithoutAnimation(
                            &StackBlock::new(|| field.setFrame(rect(bounds))),
                            field.mtm(),
                        );
                    },
                )
                .w_full()
                .h(px(44.)),
            )
    }
}

impl Drop for Field {
    fn drop(&mut self) {
        // The host accessibility array may retain the view through navigation.
        self.clear();
        self.0.removeFromSuperview();
    }
}
