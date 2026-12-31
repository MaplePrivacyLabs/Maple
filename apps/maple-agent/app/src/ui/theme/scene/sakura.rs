//! Sakura. The path over the water belongs to the dancer, the space
//! around the editor to the blossoms. The reading column stays clear.

mod chrome;
mod fox;
mod heroine;
mod park;
mod petals;
mod shore;
mod sky;

use super::sprites::Sheet;

use gpui::{Pixels, Point, point, px};

use super::{Frame, Glide, Layer, Layout, Rect, Region, Scene, artwork, glow, rect, seed};
use crate::ui::motion;

const DANCER: Layer = Layer::new(
    Region::Companion {
        x: 0.65,
        baseline: 0.9,
        scale: 0.87,
    },
    heroine::paint,
)
.actor_limit(196.);
const LAKE: Layer = Layer::new(Region::Landscape, shore::lake);

pub(crate) const SAKURA: Scene = Scene {
    welcome: &[
        Layer::new(Region::Above, sky::dawn).min_size(120., 54.),
        Layer::new(Region::Above, sky::canopy).min_size(120., 28.),
        Layer::new(Region::Above, petals::air).min_size(64., 42.),
        LAKE,
        DANCER.travel(promenade),
        Layer::new(Region::Below, petals::water).min_size(32., 42.),
        Layer::new(Region::Left, petals::side::<false>).min_size(22., 64.),
        Layer::new(Region::Right, petals::side::<true>).min_size(22., 64.),
    ],
    conversation: &[
        Layer::new(Region::Above, sky::conversation).min_size(120., 34.),
        Layer::new(Region::Above, petals::air).min_size(64., 40.),
        Layer::new(Region::Left, park::edge::<false>).min_size(22., 64.),
        Layer::new(Region::Right, park::edge::<true>).min_size(22., 64.),
    ],
    panel: &[Layer::new(Region::Full, park::panel)],
    foyer: &[
        Layer::new(Region::Full, park::pond),
        Layer::new(Region::Stage, fox::deck),
        Layer::new(Region::Full, park::drift),
    ],
    stage: &[
        Layer::new(Region::Full, park::pond),
        Layer::new(Region::Stage, heroine::paint).travel(promenade),
        Layer::new(Region::Full, park::drift),
    ],
    compact: &[LAKE, DANCER, Layer::new(Region::Full, petals::water)],
    rail: &[Layer::new(Region::Portrait, heroine::paint)],
    trim: &[Layer::new(Region::Full, chrome::trim).min_size(130., 20.)],
    corner: &[Layer::new(Region::Full, park::corner).min_size(60., 25.)],
    controls: chrome::CONTROLS,
};

fn promenade(layout: Layout, actor: Rect, seconds: f32) -> (Point<Pixels>, Glide) {
    let reach = (layout.bounds.size.width * 0.07).min(actor.size.width * 0.42);
    let step = heroine::step(seconds);
    (point(reach * step.offset, px(0.)), step)
}
