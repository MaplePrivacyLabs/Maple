//! The last train through a rainy city. The skyline and the alley share a
//! horizon in the empty space above and below the New Task column. On a
//! conversation, neon signs in the margins frame the same neighborhood.
mod cat;
mod chrome;
mod city;
mod rain;

use super::{Frame, Layer, Rect, Region, Scene, artwork, dot, glow, rect, seed};
use crate::ui::motion;

const ALLEY: Layer = Layer::new(Region::Landscape, city::alley);
const COMPANION: Layer = Layer::new(
    Region::Companion {
        x: 0.54,
        baseline: 0.90,
        scale: 0.71,
    },
    cat::paint,
)
.actor_limit(180.);
const HORIZON: Layer = Layer::new(Region::Above, city::skyline).min_size(110., 42.);
const RAIN: Layer = Layer::new(Region::Above, rain::distant).min_size(50., 30.);

pub(crate) const TOKYO: Scene = Scene {
    welcome: &[
        HORIZON,
        RAIN,
        ALLEY,
        Layer::new(Region::Below, rain::street).min_size(50., 32.),
        Layer::new(Region::Left, rain::left).min_size(15., 56.),
        Layer::new(Region::Right, rain::right).min_size(15., 56.),
        COMPANION.travel(cat::prowl),
    ],
    conversation: &[
        Layer::new(Region::Above, city::conversation).min_size(110., 42.),
        RAIN,
        Layer::new(Region::Left, city::left_margin).min_size(14., 64.),
        Layer::new(Region::Right, city::right_margin).min_size(14., 64.),
    ],
    panel: &[Layer::new(Region::Full, city::panel)],
    foyer: &[
        Layer::new(Region::Full, city::foyer),
        Layer::new(Region::Full, rain::street),
    ],
    stage: &[
        Layer::new(Region::Full, city::platform),
        Layer::new(Region::Full, rain::street),
        Layer::new(Region::Stage, cat::paint).travel(cat::prowl),
    ],
    compact: &[ALLEY, Layer::new(Region::Full, rain::street), COMPANION],
    rail: &[Layer::new(Region::Portrait, cat::paint)],
    trim: &[Layer::new(Region::Full, chrome::trim).min_size(90., 16.)],
    corner: &[Layer::new(Region::Full, city::foyer).min_size(100., 35.)],
    controls: chrome::CONTROLS,
};
