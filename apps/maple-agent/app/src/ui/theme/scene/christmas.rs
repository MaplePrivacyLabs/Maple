//! Christmas, composed like a winter postcard. The sky and the village
//! recede independently as the space around the task column shrinks.

mod chrome;
mod greenery;
mod lights;
mod park;
mod robin;
mod sky;
mod sleigh;
mod weather;

use super::{
    Frame, Glide, Layer, Layout, Rect, Region, Scene, artwork, dot, glow, rect, snowman, village,
};
use crate::ui::motion;
use gpui::{App, Pixels, Window, px};

const LANTERN_KEEPER: Layer = Layer::new(village::CLEARING, snowman::paint);
const VILLAGE: Layer = Layer::new(Region::Landscape, village::paint);

pub(crate) const WINTER_VILLAGE: Scene = Scene {
    welcome: &[
        Layer::new(Region::Above, sky::paint).min_size(120., 48.),
        Layer::new(Region::Above, sleigh::paint).min_size(660., 156.),
        Layer::new(Region::Above, weather::sky).min_size(40., 34.),
        Layer::new(Region::Above, lights::garland).min_size(120., 20.),
        VILLAGE,
        LANTERN_KEEPER.travel(across_lake),
        Layer::new(Region::Below, weather::shore).min_size(40., 34.),
        Layer::new(Region::Left, weather::left).min_size(18., 64.),
        Layer::new(Region::Right, weather::right).min_size(18., 64.),
    ],
    conversation: &[
        Layer::new(Region::Above, sky::conversation).min_size(120., 34.),
        Layer::new(Region::Above, weather::sky).min_size(60., 26.),
        Layer::new(Region::Left, left_margin).min_size(9., 54.),
        Layer::new(Region::Right, right_margin).min_size(9., 54.),
    ],
    panel: &[
        Layer::new(Region::Full, weather::panel),
        Layer::new(Region::Full, greenery::crown).min_size(150., 66.),
    ],
    foyer: &[
        Layer::new(Region::Full, park::post_office),
        Layer::new(Region::Full, weather::park),
    ],
    stage: &[
        Layer::new(Region::Full, park::ice),
        Layer::new(Region::Stage, snowman::paint).travel(across_park),
        Layer::new(Region::Full, weather::park),
    ],
    compact: &[
        VILLAGE,
        LANTERN_KEEPER,
        Layer::new(Region::Full, weather::shore).min_size(40., 34.),
    ],
    rail: &[Layer::new(Region::Portrait, snowman::paint)],
    trim: &[Layer::new(Region::Full, lights::trim).min_size(120., 20.)],
    corner: &[Layer::new(Region::Full, village::sprig).min_size(84., 25.)],
    new_task: Some(chrome::new_task),
    selected_task: Some(chrome::selected_task),
    composer: Some(chrome::composer),
    message: Some(chrome::message),
    code_header: Some(chrome::code_header),
};

/// Distribute the path across all usable ice. Even when only one side
/// of the original clearing has room, the skates never slide in place.
fn glide(seconds: f32, left: Pixels, right: Pixels) -> (Pixels, Glide) {
    let mut skate = snowman::skating(seconds);
    let reach = (left + right) * 0.5;
    skate.velocity *= (reach / px(38.)).min(1.);
    ((right - left) * 0.5 + reach * skate.offset, skate)
}

fn across_lake(layout: Layout, actor: Rect, seconds: f32) -> (Pixels, Glide) {
    let band = layout.area(Region::Landscape);
    let (house, tree) = village::foreground(band);
    let fence = house.left() + house.size.width * (324. / 380.);
    let branch = tree.center().x - tree.size.width / 3.;
    let reach = (actor.size.width * 0.9).min(band.size.width * 0.123);
    glide(
        seconds,
        (actor.left() - fence - px(5.)).clamp(px(0.), reach),
        (branch - actor.right() - px(4.)).clamp(px(0.), reach),
    )
}

fn across_park(layout: Layout, actor: Rect, seconds: f32) -> (Pixels, Glide) {
    let park = layout.bounds;
    let left = (actor.left() - park.left() - park.size.width * 0.23).max(px(0.));
    let right = (park.right() - actor.right() - px(7.)).max(px(0.));
    glide(seconds, left, right)
}

fn left_margin(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    lights::pendants(bounds, false, frame, window, cx);
    weather::left(bounds, frame, window, cx);
    greenery::corner(bounds, false, frame, window, cx);
}

fn right_margin(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    lights::pendants(bounds, true, frame, window, cx);
    weather::right(bounds, frame, window, cx);
    greenery::corner(bounds, true, frame, window, cx);
    robin::paint(bounds, frame, window, cx);
}

// A particle's identity depends only on its index. Adding more flakes as a
// window grows preserves the existing field and never restarts a trajectory.
fn seed(i: usize, stream: u32) -> f32 {
    let mut bits = (i as u32).wrapping_mul(0x9e37_79b9).wrapping_add(stream);
    bits ^= bits >> 16;
    bits = bits.wrapping_mul(0x7feb_352d);
    bits ^= bits >> 15;
    bits = bits.wrapping_mul(0x846c_a68b);
    ((bits ^ (bits >> 16)) >> 8) as f32 / 16_777_216.
}

#[cfg(test)]
mod tests {
    use super::super::assert_artwork;

    #[gpui::test]
    fn sky_and_pendants_rasterize_at_the_expected_scale(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for (bytes, width, height) in [
            (include_bytes!("christmas/aurora.svg").as_slice(), 630, 138),
            (include_bytes!("christmas/moon.svg"), 192, 192),
            (include_bytes!("christmas/north-star.svg"), 40, 40),
            (include_bytes!("christmas/crystal.svg"), 20, 20),
            (include_bytes!("christmas/cranberry.svg"), 80, 96),
            (include_bytes!("christmas/gold.svg"), 80, 96),
            (include_bytes!("christmas/bough.svg"), 104, 68),
            (include_bytes!("christmas/sleigh.svg"), 144, 100),
            (include_bytes!("christmas/reindeer.svg"), 104, 80),
        ] {
            assert_artwork(&renderer, bytes, width, height);
        }
    }
}
