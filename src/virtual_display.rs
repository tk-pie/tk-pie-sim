//! Reused niceview `VirtualDisplay` egui widget (vendored from tk-pie
//! niceview/testing). Renders the 160x68 monochrome framebuffer as scaled
//! rectangles in the niceview green. In the bench it is driven by
//! `KeyboardDisplay::draw_pixel` calls -- today from a static placeholder,
//! later from a cosim SPI observer decoding the real firmware's frames.

use eframe::egui::{Color32, Pos2, Rect, Sense, Ui, Vec2};
use niceview_lib::{color::Color, KeyboardDisplay, DISP_HEIGHT, DISP_WIDTH};

// How many actual pixels each virtual pixel should be.
const SCALE: usize = 4;
const WHITE_COLOR: Color32 = Color32::from_rgb(160, 230, 180);
const BLACK_COLOR: Color32 = Color32::from_rgb(20, 40, 30);

pub struct VirtualDisplay {
    pixels: [[Color; DISP_WIDTH]; DISP_HEIGHT],
}

impl VirtualDisplay {
    pub fn new() -> Self {
        Self {
            pixels: [[Color::White; DISP_WIDTH]; DISP_HEIGHT],
        }
    }

    /// Overwrite the whole framebuffer with a decoded frame (from the cosim SPI
    /// observer), complementing the per-pixel `KeyboardDisplay` path used by the
    /// static placeholder.
    pub fn set_frame(&mut self, frame: &[[Color; DISP_WIDTH]; DISP_HEIGHT]) {
        self.pixels = *frame;
    }

    /// Inherent helper so callers don't go through the trait's `fill_white`.
    pub fn fill_white_pixels(&mut self) {
        for row in &mut self.pixels {
            for p in row.iter_mut() {
                *p = Color::White;
            }
        }
    }

    /// Paint the framebuffer into the given egui `Ui`.
    pub fn update(&self, ui: &mut Ui) {
        let draw_area_size =
            Vec2::new((DISP_WIDTH * SCALE) as f32, (DISP_HEIGHT * SCALE) as f32)
                + Vec2::splat(1.0);
        let (response, painter) = ui.allocate_painter(draw_area_size, Sense::hover());
        let origin: Pos2 = response.rect.min;

        for (y, row) in self.pixels.iter().enumerate() {
            for (x, col) in row.iter().enumerate() {
                let start_pos =
                    origin + Vec2::new((x * SCALE) as f32, (y * SCALE) as f32);
                let rect = Rect::from_min_size(start_pos, Vec2::splat(SCALE as f32));
                painter.rect_filled(rect, 0.0, convert_color(col));
            }
        }
    }
}

impl Default for VirtualDisplay {
    fn default() -> Self {
        Self::new()
    }
}

fn convert_color(color: &Color) -> Color32 {
    match color {
        Color::Black => BLACK_COLOR,
        Color::White => WHITE_COLOR,
    }
}

impl KeyboardDisplay for VirtualDisplay {
    async fn clear_display(&mut self) {
        self.fill_white_pixels();
    }

    async fn flush(&mut self) {}

    fn fill_white(&mut self) {
        self.fill_white_pixels();
    }

    fn draw_pixel(&mut self, x: usize, y: usize, color: Color) {
        if y < DISP_HEIGHT && x < DISP_WIDTH {
            self.pixels[y][x] = color;
        }
    }

    async fn write(&mut self, _data: &[u8]) {}
}
