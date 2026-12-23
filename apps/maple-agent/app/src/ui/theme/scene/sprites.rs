//! A single cached sheet per character. Draw the pose in design coordinates
//! so atlas changes are local to the artist and never affect host layout.

use std::sync::Arc;

use gpui::{App, Bounds, Pixels, Point, RenderImage, Size, Window, point, size};

use super::{Rect, asset};

/// Source x, y, width and height in the original SVG's coordinate system.
#[derive(Clone, Copy)]
pub(super) struct Tile(
    pub(super) f32,
    pub(super) f32,
    pub(super) f32,
    pub(super) f32,
);

/// A scene can also crop parts from one sheet in window coordinates.
/// This lets dozens of particles reuse the same asset lookup and texture.
pub(super) struct Sheet {
    image: Arc<RenderImage>,
    extent: Size<f32>,
}

impl Sheet {
    pub(super) fn load(bytes: &'static [u8], window: &mut Window, cx: &mut App) -> Option<Self> {
        let image = asset(bytes, window, cx)?;
        // Embedded SVGs are rasterized at 2× regardless of monitor scale.
        let extent = image.size(0).map(|px| px.0 as f32 * 0.5);
        Some(Self { image, extent })
    }

    pub(super) fn draw(&self, [x, y, w, h]: [f32; 4], crop: Rect, window: &mut Window) {
        if crop.is_empty() {
            return;
        }
        let sx = crop.size.width / w;
        let sy = crop.size.height / h;
        let sheet = Bounds::new(
            crop.origin - point(sx * x, sy * y),
            size(sx * self.extent.width, sy * self.extent.height),
        );
        let _ = window.paint_image(
            crop,
            sheet,
            Default::default(),
            self.image.clone(),
            0,
            false,
        );
    }
}

pub(super) struct Atlas<'a> {
    sheet: Sheet,
    unit: Pixels,
    origin: Point<Pixels>,
    window: &'a mut Window,
}

impl<'a> Atlas<'a> {
    pub(super) fn new(
        bytes: &'static [u8],
        bounds: Rect,
        design_width: f32,
        window: &'a mut Window,
        cx: &mut App,
    ) -> Option<Self> {
        Some(Self {
            sheet: Sheet::load(bytes, window, cx)?,
            unit: bounds.size.width / design_width,
            origin: bounds.origin,
            window,
        })
    }

    pub(super) fn draw(&mut self, tile: Tile, p: Point<f32>) {
        self.place(tile, p, tile.2, tile.3);
    }

    /// Center a detail such as an earring or a spark, retaining its ratio.
    pub(super) fn token(&mut self, tile: Tile, center: Point<f32>, width: f32) {
        if width >= 1. {
            let height = width * tile.3 / tile.2;
            self.place(tile, center - point(width, height) * 0.5, width, height);
        }
    }

    pub(super) fn place(&mut self, Tile(x, y, w, h): Tile, p: Point<f32>, width: f32, height: f32) {
        // Snap origin and size separately. Otherwise a moving part can
        // oscillate between two sizes and sample its neighbour's texels.
        let scale = self.window.scale_factor();
        let snap = |v: Pixels| (v * scale).round() / scale;
        let origin = (self.origin + p.map(|v| self.unit * v)).map(snap);
        let extent = size(snap(self.unit * width), snap(self.unit * height));
        self.sheet
            .draw([x, y, w, h], Bounds::new(origin, extent), self.window);
    }
}
