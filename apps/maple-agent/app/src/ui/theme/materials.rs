//! Materials: what Mecha, Titanium, Enamel and Gilded are made of beyond
//! their colors. A [`Material`] rides on its look's [`Theme`] as data, and
//! the chat UI asks the accessors here how to draw the material on screen,
//! which fades with the palette during a theme change.
//!
//! [`Theme`]: super::Theme

use gpui::{Pixels, px};

use super::{
    bg_sidebar_row_selected, bg_sidebar_row_selected_hover, bg_user_bubble, blend, contrast,
    material, over, text_primary, text_secondary, text_sidebar,
};

/// One shadow of a material, kept as data so materials stay consts: offset
/// `y` down, `blur`, `spread`, a color with alpha (`0xRRGGBBAA`), and
/// whether it is carved inside the shape rather than cast outside it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Shade {
    y: f32,
    blur: f32,
    spread: f32,
    rgba: u32,
    inset: bool,
}

impl Shade {
    /// The shadow at `amount` of its strength, for a material fading in or
    /// out.
    fn shadow(self, amount: f32) -> gpui::BoxShadow {
        let mut color = gpui::rgba(self.rgba);
        color.a *= amount.clamp(0., 1.);
        gpui::BoxShadow {
            color: color.into(),
            offset: gpui::point(px(0.), px(self.y)),
            blur_radius: px(self.blur),
            spread_radius: px(self.spread),
            inset: self.inset,
        }
    }
}

/// A soft shadow cast `y` below the shape. With no blur it is the hard
/// skirt under a plastic key.
const fn cast(y: f32, blur: f32, rgba: u32) -> Shade {
    Shade {
        y,
        blur,
        spread: 0.,
        rgba,
        inset: false,
    }
}

/// A one-pixel outline around the shape.
const fn ring(rgba: u32) -> Shade {
    Shade {
        y: 0.,
        blur: 0.,
        spread: 1.,
        rgba,
        inset: false,
    }
}

/// Light catching a raised top edge: a hairline inside the top.
const fn lip(rgba: u32) -> Shade {
    Shade {
        y: 1.,
        blur: 0.,
        spread: 0.,
        rgba,
        inset: true,
    }
}

/// Shade inside a recess, falling from its top edge.
const fn carve(y: f32, blur: f32, rgba: u32) -> Shade {
    Shade {
        y,
        blur,
        spread: 0.,
        rgba,
        inset: true,
    }
}

/// Light around the shape, as a lit button gives off.
const fn glow(blur: f32, spread: f32, rgba: u32) -> Shade {
    Shade {
        y: 0.,
        blur,
        spread,
        rgba,
        inset: false,
    }
}

/// A key's own face, for keys that differ from the surface around them
/// (Enamel's enamel caps): its fills and the colors drawn on it.
/// `material_faces_and_lamps_meet_their_floors` holds the labels to the
/// text floors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Face {
    pub rest: u32,
    pub hover: u32,
    pub pressed: u32,
    /// Labels and icons.
    pub label: u32,
    /// A secondary label, such as the effort beside a model's name.
    pub detail: u32,
}

/// How a set of controls is raised: an optional face of its own, its
/// relief at rest and pressed, and how far a press sinks it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Keys {
    pub(super) face: Option<Face>,
    rest: &'static [Shade],
    pressed: &'static [Shade],
    travel: f32,
}

/// The standard round send button's corner radius: half its 32 points.
const ROUND_SEND_RADIUS: f32 = 16.;

/// The send key's outline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SendShape {
    /// The standard round button.
    Round,
    /// A rounded key, `width` by `height` points.
    Key {
        width: f32,
        height: f32,
        radius: f32,
    },
}

/// Status marks lit as lamps: each sits in a dark bezel and glows in its
/// own color.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Lamps {
    bezel: u32,
    /// How strongly a lamp glows, 0 to 1.
    glow: f32,
}

/// A sheet's size: the sidebar's width, and taller than most windows.
const SHEET_WIDTH: Pixels = px(300.);
const SHEET_HEIGHT: Pixels = px(1100.);

/// An opaque paletted image behind the sidebars, drawn `SHEET_WIDTH` by
/// `SHEET_HEIGHT` points (taller with the sidebar) and holding `scale`
/// pixels per point. Brushed metal needs 2 to keep its grain sharp on a
/// Retina screen; a smooth glaze has no detail finer than a point, so it
/// draws as well at 1 at a quarter of the bytes.
/// `sheets_keep_sidebar_type_over_their_floors` holds the sidebars' type to
/// its floors on every color it holds, and the image to its scale.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Sheet {
    image: &'static str,
    /// Read by the size test alone: the image is drawn in points, filling
    /// its box, at any scale.
    #[cfg_attr(not(test), allow(dead_code))]
    scale: f32,
}

impl Sheet {
    /// The image's least size in pixels.
    #[cfg(test)]
    fn pixels(&self) -> (u32, u32) {
        let at_scale = |points: Pixels| (f32::from(points) * self.scale).ceil() as u32;
        (at_scale(SHEET_WIDTH), at_scale(SHEET_HEIGHT))
    }
}

/// Polished metal set into a surface: an opaque image of it stretched over
/// the surface, and the colors drawn on it in place of the palette's.
/// `inlays_keep_their_labels_over_their_floors` holds them to their floors
/// on every color the image holds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Inlay {
    /// A paletted PNG, stretched to the surface.
    image: &'static str,
    /// Text and icons on the metal.
    label: u32,
    /// Secondary text, such as a row's project, and status marks.
    detail: u32,
    /// A control on the metal while hovered or pressed: a color and its
    /// alpha laid over the metal.
    press: u32,
    /// Hairlines over the metal's edge: the light along its top and the
    /// shade along its foot, each a color and its alpha.
    bevel: (u32, u32),
    /// The image's darkest and lightest colors, which bound how text reads
    /// on it while it fades; the inlay test keeps them true to the image.
    tones: (u32, u32),
}

/// Text on an inlay reads at this on every frame of a fade, or as well as
/// the palette's own text on the surface under it, if that is less (two
/// looks of opposite lightness pass through grey whatever the metal does).
const INLAY_FADE_FLOOR: f64 = 4.5;

impl Inlay {
    /// How the metal shows `amount` of the way in over `unders`, the
    /// surface's own colors (a row's at rest and hovered), beneath `texts`,
    /// the palette's colors for what is written on it; and whether that
    /// text takes the metal's inks (`inks`) instead. Text switches to the
    /// metal's ink halfway in, so it changes lightness once, in step with
    /// the metal. Where a partly shown metal would leave the text below
    /// [`INLAY_FADE_FLOOR`] on any of them, the metal holds back (before
    /// the switch) or comes forward (after it) to where the text still
    /// reads, so no frame draws it unreadable.
    fn fade(&self, amount: f32, unders: &[u32], texts: &[u32], inks: &[u32]) -> (f32, bool) {
        if amount <= 0. {
            return (0., false);
        }
        if amount >= 1. {
            return (1., true);
        }
        let metal = amount >= 0.5;
        let floor = texts
            .iter()
            .flat_map(|&text| unders.iter().map(move |&under| contrast(text, under)))
            .fold(INLAY_FADE_FLOOR, f64::min);
        let drawn = if metal { inks } else { texts };
        let (dark, light) = self.tones;
        // Contrast falls or rises with the metal's opacity, so its darkest
        // and lightest colors bound every color between.
        let reads = |opacity: f32| {
            drawn.iter().all(|&ink| {
                unders.iter().all(|&under| {
                    [dark, light]
                        .into_iter()
                        .all(|tone| contrast(ink, over(tone, under, opacity)) >= floor)
                })
            })
        };
        if reads(amount) {
            return (amount, metal);
        }
        // The opacity nearest `amount` where the text reads: between it and
        // full metal after the switch, between none and it before.
        let (mut low, mut high) = if metal { (amount, 1.) } else { (0., amount) };
        for _ in 0..10 {
            let middle = (low + high) / 2.;
            if reads(middle) == metal {
                high = middle;
            } else {
                low = middle;
            }
        }
        (if metal { high } else { low }, metal)
    }
}

/// A surface a material can inlay with metal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inlaid {
    /// Your messages' bubbles.
    Bubble,
    /// The selected sidebar row.
    Selection,
}

/// An inlay as worn now: how opaque its image is, which its bevel and
/// tints follow, and whether text on it takes the metal's colors or still
/// the palette's. Settled, the metal is whole under its own colors; while
/// a material fades, [`Inlay::fade`] keeps its text readable.
#[derive(Debug, Clone, Copy)]
pub struct WornInlay {
    inlay: Inlay,
    amount: f32,
    metal: bool,
}

impl WornInlay {
    /// The metal's image, stretched over the box it is placed in and fading
    /// with the material. Decode failures fall back to a solid mid-tone at the
    /// exact same opacity so fade contrast math (`over(tone, under, a)`) stays
    /// single-layer rather than stacking to `2a - a^2`.
    fn image(&self, radius: Pixels) -> gpui::Img {
        use gpui::prelude::*;
        let (dark, light) = self.inlay.tones;
        let mid = over(light, dark, 0.5);
        gpui::img(self.inlay.image)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .object_fit(gpui::ObjectFit::Fill)
            .opacity(self.amount)
            .with_fallback(move || {
                plate(gpui::div().size_full().bg(gpui::rgb(mid)), radius).into_any_element()
            })
    }

    /// Solid fallback tone painted behind the settled inlay (`amount >= 1.0`)
    /// so text keeps full contrast on frame 1 before async PNG decode finishes.
    /// Omitted mid-fade (`amount < 1.0`) so two semi-transparent layers never
    /// compound to `2a - a^2`.
    fn settled_backing(&self) -> Option<gpui::Div> {
        use gpui::prelude::*;
        if self.amount < 1. {
            return None;
        }
        let (dark, light) = self.inlay.tones;
        let mid = over(light, dark, 0.5);
        Some(
            gpui::div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(gpui::rgb(mid)),
        )
    }

    /// The metal's bevel over its image: drawn as a layer of its own, since
    /// a surface's inset shadows paint under its children.
    fn bevel(&self) -> gpui::Div {
        use gpui::prelude::*;
        let (light, shade) = self.inlay.bevel;
        let line = |y: f32, rgba: u32| Shade {
            y,
            blur: 0.,
            spread: 0.,
            rgba,
            inset: true,
        };
        gpui::div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .shadow(vec![
                line(1., light).shadow(self.amount),
                line(-1., shade).shadow(self.amount),
            ])
    }

    /// The metal, as the first child of the surface it covers: rounded to
    /// `radius`, the surface's own less any border.
    pub fn metal(&self, radius: Pixels) -> gpui::Div {
        use gpui::prelude::*;
        gpui::div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .children(self.settled_backing().map(|bg| plate(bg, radius)))
            .child(plate(self.image(radius), radius))
            .child(plate(self.bevel(), radius))
    }

    /// The metal of a surface `width` wide, seen through this box: for a
    /// strip laid over the surface's end, whose right edge sits `inset`
    /// short of the surface's. The metal lines up with the surface's own
    /// underneath, grain and light alike.
    pub fn metal_through(&self, width: Pixels, inset: Pixels, radius: Pixels) -> gpui::Div {
        use gpui::prelude::*;
        gpui::div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .overflow_hidden()
            .child(
                gpui::div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(-inset)
                    .w(width)
                    .children(self.settled_backing().map(|bg| plate(bg, radius)))
                    .child(plate(self.image(radius), radius))
                    .child(plate(self.bevel(), radius)),
            )
    }

    /// The metal's color for a label, or `base`, the palette's, until the
    /// metal is far enough in for its own to read better.
    pub fn label(&self, base: u32) -> u32 {
        if self.metal { self.inlay.label } else { base }
    }

    /// The metal's color for secondary text or a mark, or `base`, the
    /// palette's, as [`WornInlay::label`] chooses.
    pub fn detail(&self, base: u32) -> u32 {
        if self.metal { self.inlay.detail } else { base }
    }

    /// The tint over a hovered control on the metal.
    pub fn press(&self) -> gpui::Rgba {
        let mut color = gpui::rgba(self.inlay.press);
        color.a *= self.amount;
        color
    }

    /// The tint over a pressed control on the metal: twice the hover's, so
    /// a press reads past it.
    pub fn pressed(&self) -> gpui::Rgba {
        let hover = self.press();
        gpui::Rgba {
            a: (hover.a * 2.).min(1.),
            ..hover
        }
    }
}

/// How a finish is made beyond its colors: a sheet of its metal behind the
/// sidebars, the relief and polish of its keys, wells and cards, lamps for
/// status, and the outline of its plates. Every color text is drawn in still comes
/// from the palette, so the contrast tests keep covering what people read;
/// a key face that brings its own label colors is held to the same floors.
/// Finishes without a material draw flat, exactly as before.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Material {
    /// The metal itself, behind the sidebars.
    sheet: Option<Sheet>,
    /// The selected sidebar row's relief.
    row: &'static [Shade],
    /// The composer's chips raised as keys; `None` leaves them flat.
    pub(super) chips: Option<Keys>,
    /// Pill buttons raised as keys.
    pills: Option<Keys>,
    send: SendShape,
    send_rest: &'static [Shade],
    send_pressed: &'static [Shade],
    /// The composer box: a well, or a raised plate.
    composer: &'static [Shade],
    /// Code blocks.
    code: &'static [Shade],
    /// Your messages' bubbles and permission requests.
    card: &'static [Shade],
    /// Metal set into your messages' bubbles; `None` leaves them flat.
    bubbles: Option<Inlay>,
    /// Metal set into the selected sidebar row. Only over a sheet, where
    /// titles end in an ellipsis rather than fading into a flat copy of the
    /// row's color.
    pub(super) selection: Option<Inlay>,
    /// A coin struck for the send key, drawn over its fill under the arrow:
    /// a PNG with alpha, three times the key's size in points.
    coin: Option<&'static str>,
    lamps: Option<Lamps>,
    /// An engraved line over the sidebar's footer: its shadow, then the
    /// light just under it.
    groove: Option<(u32, u32)>,
    /// Armour plates: the top-right and bottom-left corners cut nearly
    /// square.
    plates: bool,
}

/// A surface a material shapes and gives relief.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// The selected row in a sidebar.
    Row,
    /// The composer box.
    Composer,
    /// A code block.
    Code,
    /// Your message's bubble or a permission request.
    Card,
}

/// The material on screen and how far in it is: 1 once settled, less
/// while a theme change fades one material out and the next one in.
#[derive(Debug, Clone, Copy)]
pub(super) struct Worn {
    pub(super) material: &'static Material,
    pub(super) amount: f32,
}

/// A raised set of controls as worn now: its face, if it has one of its
/// own, and its relief and press, already faded to the material's amount.
#[derive(Debug, Clone)]
pub struct WornKeys {
    pub face: Option<Face>,
    /// How far in the material is, 0 to 1.
    pub amount: f32,
    pub rest: Vec<gpui::BoxShadow>,
    pub pressed: Vec<gpui::BoxShadow>,
    pub travel: Pixels,
}

impl Worn {
    /// The material on screen `amount` of the way through a theme change
    /// from `from` (the material on screen when it began, and how far in)
    /// to `to`. The one leaving fades out over the first half and the one
    /// arriving fades in over the second, so two never show at once; a
    /// change back to the material on screen picks it up where it is.
    pub(super) fn crossfade(
        from: Option<(&'static Material, f32)>,
        to: Option<&'static Material>,
        amount: f32,
    ) -> Option<Worn> {
        if let (Some((from, start)), Some(to)) = (from, to)
            && std::ptr::eq(from, to)
        {
            return Some(Worn {
                material: to,
                amount: start + (1. - start) * amount,
            });
        }
        if amount < 0.5 {
            from.map(|(material, start)| Worn {
                material,
                amount: start * (1. - amount * 2.),
            })
        } else {
            to.map(|material| Worn {
                material,
                amount: amount * 2. - 1.,
            })
        }
    }

    fn keys(self, keys: Keys) -> WornKeys {
        WornKeys {
            face: keys.face,
            amount: self.amount,
            rest: self.shadows(keys.rest),
            pressed: self.shadows(keys.pressed),
            travel: px(keys.travel * self.amount),
        }
    }

    fn shadows(self, shades: &[Shade]) -> Vec<gpui::BoxShadow> {
        shades
            .iter()
            .map(|shade| shade.shadow(self.amount))
            .collect()
    }
}

impl WornKeys {
    /// `base`, the palette's color for this part, moved toward `face`'s
    /// as far as the material has come in.
    pub fn tint(&self, base: u32, face: impl FnOnce(&Face) -> u32) -> u32 {
        self.face
            .as_ref()
            .map_or(base, |own| blend(base, face(own), self.amount))
    }
}

/// The worn material's relief for `part`; empty without one.
pub fn relief(part: Part) -> Vec<gpui::BoxShadow> {
    material().map_or_else(Vec::new, |worn| {
        worn.shadows(match part {
            Part::Row => worn.material.row,
            Part::Composer => worn.material.composer,
            Part::Code => worn.material.code,
            Part::Card => worn.material.card,
        })
    })
}

/// The composer's chips as keys, if the worn material raises them.
pub fn chip_keys() -> Option<WornKeys> {
    material().and_then(|worn| Some(worn.keys(worn.material.chips?)))
}

/// [`WornKeys::tint`] for the composer's chips without building their
/// relief, for colors drawn on every frame: `base` while they are flat or
/// have no face of their own.
pub fn chip_tint(base: u32, face: impl FnOnce(&Face) -> u32) -> u32 {
    material()
        .and_then(|worn| Some((worn.amount, worn.material.chips?.face?)))
        .map_or(base, |(amount, own)| blend(base, face(&own), amount))
}

/// How far in the material raising the composer's chips is, 0 while they
/// are flat: [`chip_keys`]'s `amount` without building their relief.
pub fn chips_raised() -> f32 {
    material()
        .filter(|worn| worn.material.chips.is_some())
        .map_or(0., |worn| worn.amount)
}

/// How far in a material that cuts its surfaces as plates ([`plate`]) is,
/// 0 without one.
pub fn plated() -> f32 {
    material()
        .filter(|worn| worn.material.plates)
        .map_or(0., |worn| worn.amount)
}

/// Pill buttons as keys, if the worn material raises them.
pub fn pill_keys() -> Option<WornKeys> {
    material().and_then(|worn| Some(worn.keys(worn.material.pills?)))
}

/// The send key as worn: its outline, its relief at rest and pressed, and
/// how far a press sinks it. Without a material, the standard round
/// button with no relief.
pub fn send_key() -> (SendShape, WornKeys) {
    match material() {
        Some(worn) => {
            let shape = match worn.material.send {
                SendShape::Key {
                    width,
                    height,
                    radius,
                } => {
                    // Grow from the 32-point circle as the material comes
                    // in: its corners start at the circle's own radius, 16,
                    // so the outline changes over the whole fade.
                    let toward = |from: f32, to: f32| from + (to - from) * worn.amount;
                    SendShape::Key {
                        width: toward(32., width),
                        height: toward(32., height),
                        radius: toward(ROUND_SEND_RADIUS, radius),
                    }
                }
                SendShape::Round => SendShape::Round,
            };
            (
                shape,
                worn.keys(Keys {
                    face: None,
                    rest: worn.material.send_rest,
                    pressed: worn.material.send_pressed,
                    travel: 1.,
                }),
            )
        }
        None => (
            SendShape::Round,
            WornKeys {
                face: None,
                amount: 0.,
                rest: Vec::new(),
                pressed: Vec::new(),
                travel: px(0.),
            },
        ),
    }
}

/// Round `element`'s corners as the worn material shapes its surfaces:
/// evenly, or as an armour plate whose top-right and bottom-left corners
/// are cut nearly square.
pub fn plate<E: gpui::Styled>(element: E, radius: Pixels) -> E {
    match material() {
        Some(worn) if worn.material.plates => {
            let big = radius + px(2.) * worn.amount;
            let small = radius + (px(2.) - radius) * worn.amount;
            element
                .rounded_tl(big)
                .rounded_br(big)
                .rounded_tr(small)
                .rounded_bl(small)
        }
        _ => element.rounded(radius),
    }
}

/// [`plate`] for a pill: fully round, or a plate a little rounder than a
/// card's.
pub fn plate_pill<E: gpui::Styled>(element: E) -> E {
    match material() {
        Some(worn) if worn.material.plates => plate(element, px(12.)),
        _ => element.rounded_full(),
    }
}

/// The worn material's sheet, for the first child of a sidebar or of a
/// part of one that must hide what scrolls beneath it while showing the
/// metal: `top` is how far below the sidebar's top the part starts and
/// `height` the sidebar's height. The sheet sits at its own width from the
/// sidebar's top left and is as tall as the sidebar, or its own height if
/// that is more, so the pieces every part draws line up. It is clipped to
/// the part and never takes the pointer.
pub fn sheet(top: Pixels, height: Pixels) -> Option<gpui::Div> {
    use gpui::prelude::*;
    let worn = material()?;
    let path = worn.material.sheet?.image;
    Some(
        gpui::div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .overflow_hidden()
            .child(
                gpui::img(path)
                    .absolute()
                    .left_0()
                    .top(-top)
                    .w(SHEET_WIDTH)
                    .h(height.max(SHEET_HEIGHT))
                    .object_fit(gpui::ObjectFit::Cover)
                    .opacity(worn.amount),
            ),
    )
}

/// Whether a sheet is behind the sidebars. Their parts then leave their own
/// background clear, and titles end in an ellipsis: a fade into a flat
/// color can't match the metal behind it.
pub fn sheet_worn() -> bool {
    material().is_some_and(|worn| worn.material.sheet.is_some())
}

/// The metal the worn material sets into `part`, if any.
pub fn inlay(part: Inlaid) -> Option<WornInlay> {
    let worn = material()?;
    let inlay = match part {
        Inlaid::Bubble => worn.material.bubbles,
        Inlaid::Selection => worn.material.selection,
    }?;
    // The surface under the metal and the palette's text on it: a bubble's
    // message and any secondary text on it, or a selected row's title and
    // project line, on its fill at rest and hovered (or holding its menu
    // open).
    let (amount, metal) = match part {
        Inlaid::Bubble => inlay.fade(
            worn.amount,
            &[bg_user_bubble()],
            &[text_primary(), text_secondary()],
            &[inlay.label, inlay.detail],
        ),
        Inlaid::Selection => inlay.fade(
            worn.amount,
            &[bg_sidebar_row_selected(), bg_sidebar_row_selected_hover()],
            &[text_sidebar(), text_secondary()],
            &[inlay.label, inlay.detail],
        ),
    };
    Some(WornInlay {
        inlay,
        amount,
        metal,
    })
}

/// Text on your message's bubble: the palette's, or the label of the metal
/// set into it.
pub fn bubble_text() -> u32 {
    let base = text_primary();
    inlay(Inlaid::Bubble).map_or(base, |inlay| inlay.label(base))
}

/// The metal set into your message's bubble, if any, as the bubble's first
/// child (the bubble `relative`): rounded to `radius`, the bubble's less
/// its border.
pub fn bubble_inlay(radius: Pixels) -> Option<gpui::Div> {
    inlay(Inlaid::Bubble).map(|inlay| inlay.metal(radius))
}

/// The send key's coin, if the worn material strikes one, fading with it:
/// for the key's fill layer, under the arrow.
pub fn coin() -> Option<gpui::Img> {
    use gpui::prelude::*;
    let worn = material()?;
    let path = worn.material.coin?;
    Some(
        gpui::img(path)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .object_fit(gpui::ObjectFit::Fill)
            .opacity(worn.amount),
    )
}

/// A status mark's lamp, if the worn material lights them: the bezel it
/// sits in and the glow around it, in `color`.
pub fn lamp(color: u32) -> Vec<gpui::BoxShadow> {
    material()
        .and_then(|worn| Some((worn, worn.material.lamps?)))
        .map_or_else(Vec::new, |(worn, lamps)| {
            let glow_alpha = (lamps.glow * 255.).round() as u32;
            worn.shadows(&[ring(lamps.bezel), glow(6., 1., (color << 8) | glow_alpha)])
        })
}

/// The engraved line over a sidebar's footer, if the worn material cuts
/// one: the line's color, and the light just under it. The light is drawn
/// as a hairline of its own so it shows over a sheet.
pub fn groove() -> Option<(gpui::Rgba, gpui::Rgba)> {
    let worn = material()?;
    let (shadow, light) = worn.material.groove?;
    let fade = |rgba: u32| {
        let mut color = gpui::rgba(rgba);
        color.a *= worn.amount;
        color
    };
    Some((fade(shadow), fade(light)))
}

/// Satin titanium, a denser grade of the sheet, set into the selected row:
/// graphite type on it, a light hairline along its top and shade along its
/// foot.
const TITANIUM_STRIP: Inlay = Inlay {
    image: "materials/titanium-plate.png",
    label: 0x182025,
    detail: 0x28333c,
    press: 0x101a220e,
    bevel: (0xffffff8c, 0x18232d45),
    tones: (0xb2b9c0, 0xdbdfe2),
};

/// Satin titanium: brushed titanium behind the sidebars, the selected row a
/// darker machined strip set into it, a recessed composer and code blocks,
/// and an engraved line over the footer. The composer's keys stay flat.
pub(super) static TITANIUM_MATERIAL: Material = Material {
    sheet: Some(Sheet {
        image: "materials/titanium-sheet.png",
        scale: 2.,
    }),
    row: &[ring(0x40505eae), cast(1., 2., 0x18232d21)],
    chips: None,
    pills: None,
    send: SendShape::Round,
    send_rest: &[lip(0xffffff40), cast(1., 2., 0x18232d38)],
    send_pressed: &[carve(1., 2., 0x53170652)],
    composer: &[carve(1., 3., 0x19263120), cast(1., 0., 0xffffffa6)],
    code: &[carve(1., 2., 0x1926311a)],
    card: &[lip(0xffffff73)],
    bubbles: None,
    selection: Some(TITANIUM_STRIP),
    coin: None,
    lamps: None,
    groove: Some((0x36434f45, 0xffffffad)),
    plates: false,
};

/// Lapis enamel: glazed blue enamel behind the sidebars, the composer's
/// chips raised as enamel caps with a pale rim, a pale blue send key,
/// status marks lit as small lamps, and an engraved line over the footer.
pub(super) static ENAMEL_MATERIAL: Material = Material {
    // A smooth glaze, unbrushed: nothing finer than a point to keep.
    sheet: Some(Sheet {
        image: "materials/enamel-sheet.png",
        scale: 1.,
    }),
    row: &[lip(0xc7e8ff3d), ring(0x89bae9b0), cast(1., 2., 0x070d2366)],
    chips: Some(Keys {
        face: Some(Face {
            rest: 0x213964,
            hover: 0x294879,
            pressed: 0x182f58,
            label: 0xe7f2ff,
            detail: 0xb2ccf1,
        }),
        rest: &[lip(0xc8e8ff36), ring(0x527fb58c), cast(1., 2., 0x060d2266)],
        pressed: &[carve(1., 2., 0x060d2280), ring(0x527fb58c)],
        travel: 1.,
    }),
    pills: None,
    send: SendShape::Key {
        width: 34.,
        height: 34.,
        radius: 17.,
    },
    send_rest: &[lip(0xe7f5ff85), ring(0x315e96cc), cast(1., 3., 0x060d2280)],
    send_pressed: &[carve(1., 2., 0x11294c66)],
    composer: &[carve(1., 3., 0x060d2266)],
    code: &[carve(1., 3., 0x060d2273)],
    card: &[lip(0xb7deff14)],
    bubbles: None,
    selection: None,
    coin: None,
    lamps: Some(Lamps {
        bezel: 0x050d24cc,
        glow: 0.18,
    }),
    groove: Some((0x081332e6, 0x5686be66)),
    plates: false,
};

/// White armour plates: corners cut like plate armour, a raised composer
/// plate, a red send plate and a yellow selection ringed in its shadow.
pub(super) static MECHA_MATERIAL: Material = Material {
    sheet: None,
    row: &[ring(0x8c640052), cast(1., 2., 0x0e163029)],
    chips: None,
    pills: Some(Keys {
        face: None,
        rest: &[cast(1., 2., 0x0e163024)],
        pressed: &[carve(1., 2., 0x0e163029)],
        travel: 1.,
    }),
    send: SendShape::Key {
        width: 40.,
        height: 30.,
        radius: 10.,
    },
    send_rest: &[cast(1., 2., 0x780a004d)],
    send_pressed: &[carve(1., 2., 0x50000059)],
    composer: &[cast(1., 3., 0x0e163014), cast(8., 20., 0x0e16300f)],
    code: &[],
    card: &[cast(1., 2., 0x0e163012)],
    bubbles: None,
    selection: None,
    coin: None,
    lamps: None,
    // The seam between two plates.
    groove: Some((0x0e163033, 0xffffffcc)),
    plates: true,
};

/// Brushed antique gold, set into Gilded's bubbles and selected row: ink on
/// it, a bronze detail line, a light hairline along its top and shade along
/// its foot.
const GILDED_PLATE: Inlay = Inlay {
    image: "materials/gilded-plate.png",
    label: 0x1a1203,
    detail: 0x33210a,
    press: 0x1a12031f,
    bevel: (0xfff4d680, 0x24180461),
    tones: (0xb18f4c, 0xf2e3bb),
};

/// Black and gold: brushed black metal behind the sidebars, lit from above;
/// your messages and the selected row inlaid with polished gold under ink;
/// cards, keys and the composer edged in hairlines that catch the light; a
/// gold coin to send; status marks lit as lamps; a groove over the footer.
pub(super) static GILDED_MATERIAL: Material = Material {
    sheet: Some(Sheet {
        image: "materials/gilded-sheet.png",
        scale: 2.,
    }),
    row: &[ring(0x5e4714ff), cast(1., 3., 0x000000b3)],
    chips: Some(Keys {
        face: None,
        rest: &[lip(0xffecbe12), ring(0x3a3222ff), cast(1., 2., 0x00000073)],
        pressed: &[carve(1., 2., 0x00000080), ring(0x3a3222ff)],
        travel: 1.,
    }),
    pills: Some(Keys {
        face: None,
        rest: &[lip(0xfff4d659), ring(0x5e4714ff), cast(1., 2., 0x00000080)],
        pressed: &[carve(1., 2., 0x24180466), ring(0x5e4714ff)],
        travel: 1.,
    }),
    send: SendShape::Key {
        width: 36.,
        height: 36.,
        radius: 18.,
    },
    send_rest: &[ring(0x5e4714ff), cast(1., 3., 0x000000b3)],
    send_pressed: &[ring(0x5e4714ff), carve(1., 2., 0x24180466)],
    composer: &[ring(0x5c4a26ff), carve(1., 3., 0x00000080)],
    code: &[carve(1., 3., 0x0000008c)],
    card: &[lip(0xffecbe0d), cast(1., 2., 0x00000073)],
    bubbles: Some(GILDED_PLATE),
    selection: Some(GILDED_PLATE),
    coin: Some("materials/gilded-coin.png"),
    lamps: Some(Lamps {
        bezel: 0x000000b3,
        glow: 0.45,
    }),
    groove: Some((0x050403ff, 0x2a2418ff)),
    plates: false,
};

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::super::{
        PaletteId, Preference, TestThemeGuard, accent, apply_preference, luminance, shading,
        transition_to,
    };
    use super::*;
    use crate::ui::motion;

    /// The choice that wears `id`.
    fn wearing(id: PaletteId) -> Preference {
        Preference::ALL
            .into_iter()
            .find(|choice| choice.fixed_palette() == Some(id))
            .expect("every palette is a choice")
    }

    /// A choice made while a material is fading starts from the material on
    /// screen: back to the one leaving, it returns from where it is; on to
    /// a third, the one arriving fades back out first. Nothing jumps, and
    /// two never show at once.
    #[gpui::test]
    fn an_interrupted_material_fade_carries_on_from_the_screen(cx: &mut gpui::TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        let worn = || {
            material().map(|worn| {
                let name = [
                    (&MECHA_MATERIAL, "mecha"),
                    (&GILDED_MATERIAL, "gilded"),
                    (&TITANIUM_MATERIAL, "titanium"),
                ]
                .into_iter()
                .find(|(material, _)| std::ptr::eq(*material, worn.material))
                .map_or("other", |(_, name)| name);
                (name, worn.amount)
            })
        };
        // The materials seen from `from` over one fade, in steps.
        let course = |from: Instant| {
            (0..=40)
                .map(|step| {
                    motion::set_test_now(Some(from + motion::RECOLOR.duration * step / 40));
                    worn()
                })
                .collect::<Vec<_>>()
        };
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Mecha, cx);
            transition_to(Preference::Gilded, cx);
        });
        let back = start + motion::RECOLOR.duration / 8;
        motion::set_test_now(Some(back));
        let leaving = worn().expect("Mecha is still fading out");
        assert!(
            leaving.0 == "mecha" && leaving.1 > 0. && leaving.1 < 1.,
            "{leaving:?}"
        );

        cx.update(|cx| transition_to(Preference::Mecha, cx));
        assert_eq!(worn(), Some(leaving), "no jump");
        let returning = course(back);
        assert!(
            returning
                .windows(2)
                .all(|pair| pair[0].unwrap().0 == "mecha"
                    && pair[1].unwrap().1 >= pair[0].unwrap().1),
            "{returning:?}"
        );
        assert_eq!(returning.last(), Some(&Some(("mecha", 1.))));

        let on = back + motion::RECOLOR.duration * 2;
        motion::set_test_now(Some(on));
        cx.update(|cx| transition_to(Preference::Gilded, cx));
        let third = on + motion::RECOLOR.duration * 3 / 4;
        motion::set_test_now(Some(third));
        let arriving = worn().expect("Gilded is fading in");
        assert!(arriving.0 == "gilded" && arriving.1 < 1., "{arriving:?}");
        cx.update(|cx| transition_to(Preference::Titanium, cx));
        assert_eq!(worn(), Some(arriving), "no jump");
        let seen: Vec<_> = course(third).into_iter().flatten().collect();
        let first_titanium = seen
            .iter()
            .position(|(name, _)| *name == "titanium")
            .expect("Titanium arrives");
        let (out, into) = seen.split_at(first_titanium);
        assert!(
            out.iter().all(|(name, _)| *name == "gilded")
                && out.windows(2).all(|pair| pair[1].1 <= pair[0].1),
            "{out:?}"
        );
        assert!(
            into.iter().all(|(name, _)| *name == "titanium")
                && into.windows(2).all(|pair| pair[1].1 >= pair[0].1),
            "{into:?}"
        );
        assert_eq!(into.last(), Some(&("titanium", 1.)));
        motion::set_test_now(None);
    }

    /// Looks without a material draw flat. A change between materials fades
    /// the old one out and then the new one in, never both at once, and
    /// settles with the new one whole; a look without one fades out alone.
    #[gpui::test]
    fn materials_fade_out_then_in(cx: &mut gpui::TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Carbon, cx);
        });
        assert!(material().is_none());
        assert!(relief(Part::Card).is_empty() && !sheet_worn() && groove().is_none());
        assert!(lamp(accent()).is_empty());

        cx.update(|cx| apply_preference(Preference::Mecha, cx));
        let worn = material().expect("Mecha wears a material");
        assert!(std::ptr::eq(worn.material, &MECHA_MATERIAL) && worn.amount == 1.);
        assert!(!relief(Part::Composer).is_empty() && groove().is_some());

        cx.update(|cx| transition_to(Preference::Gilded, cx));
        let steps = 40;
        let mut seen = Vec::new();
        for step in 0..=steps {
            motion::set_test_now(Some(start + motion::RECOLOR.duration * step / steps));
            if let Some(worn) = material() {
                let gilded = std::ptr::eq(worn.material, &GILDED_MATERIAL);
                assert!(gilded || std::ptr::eq(worn.material, &MECHA_MATERIAL));
                seen.push((gilded, worn.amount));
            }
        }
        let first_gilded = seen
            .iter()
            .position(|(gilded, _)| *gilded)
            .expect("Gilded arrives");
        assert!(first_gilded > 0, "Mecha fades out first");
        assert!(
            seen[first_gilded..].iter().all(|(gilded, _)| *gilded),
            "then only Gilded"
        );
        let (leaving, arriving) = seen.split_at(first_gilded);
        assert!(
            leaving.windows(2).all(|pair| pair[1].1 <= pair[0].1),
            "{leaving:?}"
        );
        assert!(
            arriving.windows(2).all(|pair| pair[1].1 >= pair[0].1),
            "{arriving:?}"
        );
        motion::set_test_now(Some(start + motion::RECOLOR.duration * 2));
        assert_eq!(material().map(|worn| worn.amount), Some(1.));

        // To a look with none, the material only fades out.
        let later = start + motion::RECOLOR.duration * 2;
        cx.update(|cx| transition_to(Preference::Dark, cx));
        motion::set_test_now(Some(later + motion::RECOLOR.duration / 8));
        if let Some(worn) = material() {
            assert!(std::ptr::eq(worn.material, &GILDED_MATERIAL) && worn.amount < 1.);
        }
        motion::set_test_now(Some(later + motion::RECOLOR.duration * 2));
        assert!(material().is_none());
        motion::set_test_now(None);
    }

    /// A material's send key grows out of the round button over the whole
    /// of its fade: from the first frame it shows, its corners are tighter
    /// than the circle's, rather than staying round until its radius
    /// shrinks under half the key.
    #[gpui::test]
    fn the_send_key_changes_shape_over_the_whole_fade(cx: &mut gpui::TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Carbon, cx);
            transition_to(Preference::Mecha, cx);
        });
        let mut keys_seen = 0;
        for step in 0..=40 {
            motion::set_test_now(Some(start + motion::RECOLOR.duration * step / 40));
            let (
                SendShape::Key {
                    width,
                    height,
                    radius,
                },
                keys,
            ) = send_key()
            else {
                continue;
            };
            if keys.amount <= 0. {
                continue;
            }
            keys_seen += 1;
            assert!(
                radius < width.min(height) / 2.,
                "{:.2} in: radius {radius} on a {width}x{height} key draws a circle",
                keys.amount
            );
        }
        assert!(keys_seen > 1, "Mecha's key fades in over several frames");
        motion::set_test_now(None);
    }

    /// Back re-applies the theme just chosen while its material is still
    /// fading in: the material carries on from the screen rather than
    /// snapping to its end.
    #[gpui::test]
    fn the_same_choice_mid_fade_lets_the_material_finish(cx: &mut gpui::TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Mecha, cx);
            transition_to(Preference::Gilded, cx);
        });
        motion::set_test_now(Some(start + motion::RECOLOR.duration * 3 / 8));
        let shown = || material().map(|worn| worn.amount);
        let mid_way = shown();

        cx.update(|cx| transition_to(Preference::Gilded, cx));
        assert_eq!(shown(), mid_way, "no jump to the end");
        motion::set_test_now(Some(start + motion::RECOLOR.duration * 3 / 4));
        assert_ne!(shown(), mid_way, "the fade still runs");
        motion::set_test_now(Some(start + motion::RECOLOR.duration));
        assert_eq!(shown(), Some(1.));
        motion::set_test_now(None);
    }

    /// A material's key face brings its own label colors: they read at
    /// 4.5:1 on every fill the key shows. A lamp stands out from the
    /// sidebar at 3:1 by its own color or by its bezel: the dot of a task
    /// that finished unseen is the one lit.
    #[test]
    fn material_faces_and_lamps_meet_their_floors() {
        let mut failures = Vec::new();
        for id in PaletteId::ALL {
            let theme = id.theme();
            let Some(material) = theme.material else {
                continue;
            };
            let p = &theme.colors;
            if let Some(face) = material.chips.and_then(|keys| keys.face) {
                for (fill_name, fill) in [
                    ("rest", face.rest),
                    ("hover", face.hover),
                    ("pressed", face.pressed),
                ] {
                    for (label_name, label) in [("label", face.label), ("detail", face.detail)] {
                        let ratio = contrast(label, fill);
                        if ratio < 4.5 {
                            failures.push(format!(
                                "{id:?}: chip {label_name} on its {fill_name} face is {ratio:.2}:1"
                            ));
                        }
                    }
                }
            }
            if material.selection.is_some() && material.sheet.is_none() {
                failures.push(format!(
                    "{id:?}: inlays the selection without a sheet, where titles fade into it"
                ));
            }
            if let Some(lamps) = material.lamps {
                let bezel = over(
                    lamps.bezel >> 8,
                    p.bg_sidebar,
                    (lamps.bezel & 0xff) as f32 / 255.,
                );
                let rim = contrast(bezel, p.bg_sidebar);
                let own = contrast(p.sidebar_finished, p.bg_sidebar);
                if own.max(rim) < 3. {
                    failures.push(format!(
                        "{id:?}: finished lamp is {own:.2}:1, its bezel {rim:.2}:1"
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A sheet is the metal behind the sidebars, under everything in them.
    /// It is opaque, `SHEET_WIDTH` by `SHEET_HEIGHT` at its scale (2x for
    /// brushed metal, 1x for a smooth glaze, and no larger, since a sheet
    /// is the biggest asset a finish ships), and on every color it holds
    /// (read from its palette) the sidebars' text, muted text, secondary
    /// text (Settings' unselected pages) and icons meet their floors, and
    /// so do the focus ring, Application Vim's marker and a pinned task's
    /// pin.
    #[test]
    fn sheets_keep_sidebar_type_over_their_floors() {
        let mut failures = Vec::new();
        for id in PaletteId::ALL {
            let theme = id.theme();
            let Some(sheet) = theme.material.and_then(|material| material.sheet) else {
                continue;
            };
            let p = &theme.colors;
            let path = sheet.image;
            let image = read_png(path);
            if (image.width, image.height) != sheet.pixels() {
                failures.push(format!(
                    "{id:?}: {path} is {}x{}, not {:?} at {}x",
                    image.width,
                    image.height,
                    sheet.pixels(),
                    sheet.scale
                ));
            }
            if image.alphas.iter().any(|&alpha| alpha < 0xff) {
                failures.push(format!("{id:?}: {path} is not opaque"));
            }
            for &color in &image.colors {
                for (what, fg, floor) in [
                    ("text", p.text_sidebar, 4.5),
                    ("muted text", p.text_muted, 4.5),
                    ("secondary text and icons", p.text_secondary, 4.5),
                    ("focus ring and Vim marker", p.accent_ink, 3.),
                    ("pin", p.accent_ink_strong, 3.),
                    ("running dot", p.sidebar_running, 3.),
                    ("needs-you mark", p.status_warning, 3.),
                    ("failed mark", p.sidebar_failed, 3.),
                    ("finished dot", p.sidebar_finished, 3.),
                ] {
                    let ratio = contrast(fg, color);
                    if ratio < floor {
                        failures.push(format!(
                            "{id:?}: sidebar {what} on #{color:06x} is {ratio:.2}:1"
                        ));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Metal set into a surface is opaque and at least twice the size it is
    /// most often drawn at (a one-line bubble), and on every color it holds
    /// its label and detail read at 4.5:1, and both still read as an icon
    /// (a hover button, a pinned task's pin) at 3:1 under a hovered or
    /// pressed control's tint. A coin for the send key is at least three
    /// times the key's size, and the arrow reads at 3:1 on every opaque
    /// color it holds, hovered and pressed too.
    #[test]
    fn inlays_keep_their_labels_over_their_floors() {
        let mut failures = Vec::new();
        for id in PaletteId::ALL {
            let theme = id.theme();
            let Some(material) = theme.material else {
                continue;
            };
            let p = &theme.colors;
            for (surface, inlay) in [
                ("bubble", material.bubbles),
                ("selected row", material.selection),
            ] {
                let Some(inlay) = inlay else {
                    continue;
                };
                let metal = read_png(inlay.image);
                if metal.width < 512 || metal.height < 80 {
                    failures.push(format!(
                        "{id:?}: the {surface}'s {} is {}x{}",
                        inlay.image, metal.width, metal.height
                    ));
                }
                if metal.alphas.iter().any(|&alpha| alpha < 0xff) {
                    failures.push(format!("{id:?}: the {surface}'s metal is not opaque"));
                }
                // A fade reads text against these two alone.
                let by_light = |a: &&u32, b: &&u32| luminance(**a).total_cmp(&luminance(**b));
                let tones = (
                    metal.colors.iter().min_by(by_light).copied(),
                    metal.colors.iter().max_by(by_light).copied(),
                );
                if tones != (Some(inlay.tones.0), Some(inlay.tones.1)) {
                    failures.push(format!(
                        "{id:?}: the {surface}'s tones are {:06x?}, its metal's {tones:06x?}",
                        inlay.tones
                    ));
                }
                // WornInlay::pressed lays the tint twice as strong as hover.
                let press_alpha = ((inlay.press & 0xff) as f32 / 255. * 2.).min(1.);
                for &color in &metal.colors {
                    for (what, fg) in [("label", inlay.label), ("detail", inlay.detail)] {
                        let ratio = contrast(fg, color);
                        if ratio < 4.5 {
                            failures.push(format!(
                                "{id:?}: {surface} {what} on #{color:06x} is {ratio:.2}:1"
                            ));
                        }
                    }
                    let pressed = over(inlay.press >> 8, color, press_alpha);
                    for (what, fg) in [("icon", inlay.label), ("detail icon", inlay.detail)] {
                        let ratio = contrast(fg, pressed);
                        if ratio < 3. {
                            failures.push(format!(
                                "{id:?}: {surface} {what} on pressed #{pressed:06x} is {ratio:.2}:1"
                            ));
                        }
                    }
                }
            }
            if let Some(path) = material.coin {
                let coin = read_png(path);
                let size = match material.send {
                    SendShape::Key { width, height, .. } => width.max(height),
                    SendShape::Round => ROUND_SEND_RADIUS * 2.,
                };
                if (coin.width as f32) < size * 3. || coin.width != coin.height {
                    failures.push(format!("{id:?}: {path} is {}x{}", coin.width, coin.height));
                }
                for (index, &color) in coin.colors.iter().enumerate() {
                    let opaque = coin.alphas.get(index).is_none_or(|&alpha| alpha == 0xff);
                    // At rest, and under the round button's hover and press
                    // shade, which takes its side from the gradient's top.
                    for (state, pressed) in [
                        ("", None),
                        (" hovered", Some(false)),
                        (" pressed", Some(true)),
                    ] {
                        let shaded = pressed.map_or(color, |pressed| {
                            let (toward, alpha) = shading(p.send_top, p.on_accent_mark, pressed);
                            over(toward, color, alpha)
                        });
                        let ratio = contrast(p.on_accent_mark, shaded);
                        if opaque && ratio < 3. {
                            failures.push(format!(
                                "{id:?}: the send arrow on #{color:06x}{state} is {ratio:.2}:1"
                            ));
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Text on metal reads on every frame of a fade into or out of its
    /// material, and of a fade turned back part way: on every color the
    /// metal holds, laid at the opacity drawn over the surface under it, at
    /// `INLAY_FADE_FLOOR`, or as well as the palette's own text on that
    /// surface where two looks of opposite lightness pass through grey; for
    /// the selected row, on its fill at rest and hovered. Text that eased
    /// toward the metal's ink while the metal faded in read at about 1.4:1
    /// three quarters of the way from Graphite to Gilded, and a project line
    /// held to the resting fill read at 4.2:1 on the hovered one.
    #[gpui::test]
    fn inlaid_text_reads_on_every_frame_of_a_fade(cx: &mut gpui::TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let metals: std::collections::HashMap<&str, Vec<u32>> =
            [GILDED_PLATE.image, TITANIUM_STRIP.image]
                .into_iter()
                .map(|path| (path, read_png(path).colors))
                .collect();
        let mut failures = Vec::new();
        let mut inlays_seen = 0;
        // Every frame of one fade from `from`, each inlay on screen checked.
        let mut frames = |fade: String, from: Instant| {
            for step in 0..=24 {
                motion::set_test_now(Some(from + motion::RECOLOR.duration * step / 24));
                for part in [Inlaid::Bubble, Inlaid::Selection] {
                    let Some(worn) = inlay(part) else {
                        continue;
                    };
                    inlays_seen += 1;
                    let (unders, texts) = match part {
                        Inlaid::Bubble => (
                            vec![bg_user_bubble()],
                            vec![
                                (text_primary(), worn.label(text_primary())),
                                (text_secondary(), worn.detail(text_secondary())),
                            ],
                        ),
                        // The row at rest, and hovered or holding its menu.
                        Inlaid::Selection => (
                            vec![bg_sidebar_row_selected(), bg_sidebar_row_selected_hover()],
                            vec![
                                (text_sidebar(), worn.label(text_sidebar())),
                                (text_secondary(), worn.detail(text_secondary())),
                            ],
                        ),
                    };
                    let floor = texts
                        .iter()
                        .flat_map(|&(own, _)| unders.iter().map(move |&under| contrast(own, under)))
                        .fold(INLAY_FADE_FLOOR, f64::min);
                    let worst = unders
                        .iter()
                        .flat_map(|&under| texts.iter().map(move |&(_, ink)| (under, ink)))
                        .flat_map(|(under, ink)| {
                            metals[worn.inlay.image]
                                .iter()
                                .map(move |&color| (under, ink, color))
                        })
                        .map(|(under, ink, color)| {
                            let ratio = contrast(ink, over(color, under, worn.amount));
                            (ratio, under, ink, color)
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0));
                    // A hair under, for colors between the metal's darkest
                    // and lightest that the mix rounds differently.
                    if let Some((ratio, under, ink, color)) = worst
                        && ratio < floor * 0.99
                    {
                        failures.push(format!(
                            "{fade}, frame {step}: {part:?} text #{ink:06x} on #{color:06x} at \
                             {:.2} over #{under:06x} is {ratio:.2}:1 (< {floor:.2}:1)",
                            worn.amount
                        ));
                    }
                }
            }
        };
        let inlaid = PaletteId::ALL.into_iter().filter(|id| {
            id.theme()
                .material
                .is_some_and(|material| material.bubbles.is_some() || material.selection.is_some())
        });
        for id in inlaid {
            for other in PaletteId::ALL.into_iter().filter(|other| *other != id) {
                for (from, to) in [(other, id), (id, other)] {
                    let start = Instant::now();
                    motion::set_test_now(Some(start));
                    cx.update(|cx| {
                        cx.set_reduce_motion(false);
                        apply_preference(wearing(from), cx);
                        transition_to(wearing(to), cx);
                    });
                    frames(format!("{from:?} to {to:?}"), start);
                }
            }
        }
        // Turned back with the metal part way in or out, and on to another
        // inlaid look with one still fading.
        let (gilded, titanium) = (PaletteId::Gilded, PaletteId::Titanium);
        for (from, to, then, at) in [
            (PaletteId::Dark, gilded, PaletteId::Dark, 5),
            (PaletteId::Dark, gilded, PaletteId::Dark, 7),
            (gilded, PaletteId::Dark, gilded, 1),
            (gilded, PaletteId::Dark, gilded, 3),
            (gilded, titanium, gilded, 6),
            (titanium, gilded, PaletteId::Light, 7),
        ] {
            let start = Instant::now();
            motion::set_test_now(Some(start));
            cx.update(|cx| {
                cx.set_reduce_motion(false);
                apply_preference(wearing(from), cx);
                transition_to(wearing(to), cx);
            });
            let turn = start + motion::RECOLOR.duration * at / 8;
            motion::set_test_now(Some(turn));
            cx.update(|cx| transition_to(wearing(then), cx));
            frames(format!("{from:?} to {to:?}, then {then:?} at {at}/8"), turn);
        }
        motion::set_test_now(None);
        assert!(inlays_seen > 0, "no inlay was on screen");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A paletted PNG's size, colors and their alphas, from its IHDR, PLTE
    /// and tRNS chunks.
    struct PngPalette {
        width: u32,
        height: u32,
        colors: Vec<u32>,
        alphas: Vec<u8>,
    }

    /// `assets/<path>`, read as a paletted PNG.
    fn read_png(path: &str) -> PngPalette {
        let file = format!("{}/assets/{path}", env!("CARGO_MANIFEST_DIR"));
        let png = std::fs::read(&file).unwrap_or_else(|error| panic!("{file}: {error}"));
        png_palette(&png)
    }

    fn png_palette(png: &[u8]) -> PngPalette {
        assert_eq!(png.get(..8), Some(&b"\x89PNG\r\n\x1a\n"[..]), "a PNG");
        let mut image = PngPalette {
            width: 0,
            height: 0,
            colors: Vec::new(),
            alphas: Vec::new(),
        };
        let mut at = 8;
        while let Some(header) = png.get(at..at + 8) {
            let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
            let data = &png[at + 8..at + 8 + length];
            match &header[4..] {
                b"IHDR" => {
                    image.width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    image.height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                }
                b"PLTE" => {
                    image.colors = data
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .map(|&[r, g, b]| u32::from_be_bytes([0, r, g, b]))
                        .collect();
                }
                b"tRNS" => image.alphas = data.to_vec(),
                _ => {}
            }
            at += 12 + length;
        }
        assert!(!image.colors.is_empty(), "a paletted PNG");
        image
    }
}
