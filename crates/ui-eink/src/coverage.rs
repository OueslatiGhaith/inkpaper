use embedded_graphics::{
    Pixel as EgPixel,
    geometry::Point as EgPoint,
    pixelcolor::{Gray2, GrayColor},
    prelude::DrawTarget as EgDrawTarget,
};

use inkpaper_ui::{Color, GlyphBitmap, Luminance, Point, Rect};

use crate::{
    EInkPaintReport,
    tone::{binary_dither_gray2, gray2_tone},
};

/// the least coverage that inks a pixel in binary output: 7/16 of a pixel.
///
/// crosspoint inks from 25% coverage, but its outlines are hinted so stems already sit
/// on whole pixels. Ours are not, and at 25% every stem grows by a pixel: text
/// measured 28-50% heavier than its outlines (`cargo xtask text-quality`). From 7/16
/// the weight stays within 15% of the outlines at reader sizes
pub const DEFAULT_MIN_INK_COVERAGE: u8 = 112;

/// a coverage bitmap handed to a target's fast blitter. The blitter must ink exactly
/// the pixels [`inks`] accepts
#[derive(Debug, Clone, Copy)]
pub struct EInkCoverageBitmap<'a> {
    coverage: &'a [u8],
    width: u16,
    height: u16,
    origin: Point,
    foreground: Gray2,
    clip: Rect,
    min_coverage: u8,
}

impl<'a> EInkCoverageBitmap<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        coverage: &'a [u8],
        width: u16,
        height: u16,
        origin: Point,
        foreground: Gray2,
        clip: Rect,
        min_coverage: u8,
    ) -> Self {
        debug_assert_eq!(
            coverage.len(),
            usize::from(width).saturating_mul(usize::from(height))
        );

        Self {
            coverage,
            width,
            height,
            origin,
            foreground,
            clip,
            min_coverage,
        }
    }

    pub const fn coverage(self) -> &'a [u8] {
        self.coverage
    }

    pub const fn width(self) -> u16 {
        self.width
    }

    pub const fn height(self) -> u16 {
        self.height
    }

    pub const fn origin(self) -> Point {
        self.origin
    }

    pub const fn foreground(self) -> Gray2 {
        self.foreground
    }

    pub const fn clip(self) -> Rect {
        self.clip
    }

    pub const fn min_coverage(self) -> u8 {
        self.min_coverage
    }
}

pub type EInkCoverageBlitter<D> =
    for<'bitmap> fn(&mut D, EInkCoverageBitmap<'bitmap>) -> Option<u64>;

#[derive(Debug)]
pub enum EInkCoverageMode<D> {
    /// native gray output: pixels with at least half coverage take the foreground
    BinaryThreshold,
    /// binary output: pixels with at least `min_coverage` are inked, and gray
    /// foregrounds are dithered so the panel still only sees black and white
    InkThreshold {
        min_coverage: u8,
        blitter: Option<EInkCoverageBlitter<D>>,
    },
    AlphaBlend {
        read_pixel: fn(&D, EgPoint) -> Option<Gray2>,
    },
}

impl<D> Copy for EInkCoverageMode<D> {}

impl<D> Clone for EInkCoverageMode<D> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D> EInkCoverageMode<D> {
    pub const fn binary_threshold() -> Self {
        Self::BinaryThreshold
    }

    pub const fn ink_threshold(min_coverage: u8) -> Self {
        Self::InkThreshold {
            min_coverage,
            blitter: None,
        }
    }

    pub const fn ink_threshold_with_blitter(
        min_coverage: u8,
        blitter: EInkCoverageBlitter<D>,
    ) -> Self {
        Self::InkThreshold {
            min_coverage,
            blitter: Some(blitter),
        }
    }

    pub const fn alpha_blend(read_pixel: fn(&D, EgPoint) -> Option<Gray2>) -> Self {
        Self::AlphaBlend { read_pixel }
    }
}

pub(super) fn color_to_gray2(color: Color) -> Gray2 {
    luminance_to_gray2(color.luminance())
}

pub(super) fn luminance_to_gray2(luminance: Luminance) -> Gray2 {
    let value = u32::from(luminance.get());

    let level = (value.saturating_mul(3).saturating_add(127)) / 255;

    Gray2::new(level as u8)
}

fn gray2_luminance(color: Gray2) -> Luminance {
    Luminance::new(color.luma().saturating_mul(85))
}

pub(super) fn alpha_blend_gray2(foreground: Color, background: Gray2, coverage: u8) -> Gray2 {
    if coverage == 0 {
        return background;
    }

    if coverage == u8::MAX {
        return color_to_gray2(foreground);
    }

    let foreground = u32::from(foreground.luminance().get());
    let background = u32::from(gray2_luminance(background).get());

    let alpha = u32::from(coverage);
    let inverse = 255u32.saturating_sub(alpha);

    let blended = foreground
        .saturating_mul(alpha)
        .saturating_add(background.saturating_mul(inverse))
        .saturating_add(127)
        / 255;

    luminance_to_gray2(Luminance::new(u8::try_from(blended).unwrap_or(u8::MAX)))
}

pub(super) fn draw_coverage_bitmap<D>(
    target: &mut D,
    report: &mut EInkPaintReport,
    bitmap: &GlyphBitmap<'_>,
    origin: Point,
    color: Color,
    clip: Rect,
    coverage_mode: EInkCoverageMode<D>,
) -> Result<(), D::Error>
where
    D: EgDrawTarget<Color = Gray2>,
{
    let width = usize::from(bitmap.width());
    let height = usize::from(bitmap.height());

    if width == 0 || height == 0 {
        record_coverage_trace(0, 0);

        #[cfg(feature = "metrics")]
        report.record_coverage_bitmap(0, 0);

        #[cfg(not(feature = "metrics"))]
        let _ = report;

        return Ok(());
    }

    let coverage = bitmap.coverage();

    debug_assert_eq!(coverage.len(), width.saturating_mul(height));

    let foreground = color_to_gray2(color);
    let darkness = bitmap.darkness();

    let samples = u64::try_from(coverage.len()).unwrap_or(u64::MAX);

    match coverage_mode {
        EInkCoverageMode::BinaryThreshold => {
            let min_coverage = darkness.min_coverage_for(128);

            let mut accepted = 0u64;

            let pixels = coverage
                .iter()
                .copied()
                .enumerate()
                .filter_map(|(index, coverage)| {
                    if coverage < min_coverage {
                        return None;
                    }

                    let point = coverage_point(origin, width, index)?;

                    if !point_in_rect(point, clip) {
                        return None;
                    }

                    if cfg!(feature = "metrics") || inkpaper_trace::__private::enabled() {
                        accepted += 1;
                    }

                    Some(EgPixel(point, foreground))
                });

            let result = target.draw_iter(pixels);

            record_coverage_trace(samples, accepted);

            #[cfg(feature = "metrics")]
            report.record_coverage_bitmap(samples, accepted);

            #[cfg(not(feature = "metrics"))]
            let _ = report;

            result
        }

        EInkCoverageMode::InkThreshold {
            min_coverage,
            blitter,
        } => {
            // the gain moves the threshold rather than each sample, so a fast
            // blitter sees plain coverage
            let min_coverage = darkness.min_coverage_for(min_coverage);

            if let Some(blitter) = blitter {
                let bitmap = EInkCoverageBitmap::new(
                    coverage,
                    bitmap.width(),
                    bitmap.height(),
                    origin,
                    foreground,
                    clip,
                    min_coverage,
                );

                if let Some(accepted) = blitter(target, bitmap) {
                    record_coverage_trace(samples, accepted);

                    #[cfg(feature = "metrics")]
                    report.record_coverage_bitmap(samples, accepted);

                    #[cfg(not(feature = "metrics"))]
                    let _ = report;

                    return Ok(());
                }
            }

            let mut accepted = 0u64;

            let pixels = coverage
                .iter()
                .copied()
                .enumerate()
                .filter_map(|(index, coverage)| {
                    let point = coverage_point(origin, width, index)?;

                    if !point_in_rect(point, clip) || !inks(coverage, min_coverage) {
                        return None;
                    }

                    if cfg!(feature = "metrics") || inkpaper_trace::__private::enabled() {
                        accepted += 1;
                    }

                    Some(EgPixel(point, binary_dither_gray2(foreground, point)))
                });

            let result = target.draw_iter(pixels);

            record_coverage_trace(samples, accepted);

            #[cfg(feature = "metrics")]
            report.record_coverage_bitmap(samples, accepted);

            #[cfg(not(feature = "metrics"))]
            let _ = report;

            result
        }

        EInkCoverageMode::AlphaBlend { read_pixel } => {
            // the frame needs native gray only where blending produced it
            report.include(gray2_tone(foreground));

            let mut accepted = 0u64;

            let solid_pixels =
                coverage
                    .iter()
                    .copied()
                    .enumerate()
                    .filter_map(|(index, coverage)| {
                        if darkness.apply(coverage) != u8::MAX {
                            return None;
                        }

                        let point = coverage_point(origin, width, index)?;

                        if !point_in_rect(point, clip) {
                            return None;
                        }

                        if cfg!(feature = "metrics") || inkpaper_trace::__private::enabled() {
                            accepted += 1;
                        }

                        Some(EgPixel(point, foreground))
                    });

            target.draw_iter(solid_pixels)?;

            for (index, coverage) in coverage.iter().copied().enumerate() {
                let coverage = darkness.apply(coverage);

                if coverage == 0 || coverage == u8::MAX {
                    continue;
                }

                let Some(point) = coverage_point(origin, width, index) else {
                    continue;
                };

                if !point_in_rect(point, clip) {
                    continue;
                }

                let Some(background) = read_pixel(&*target, point) else {
                    continue;
                };

                let color = alpha_blend_gray2(color, background, coverage);

                report.include(gray2_tone(color));

                target.draw_iter(core::iter::once(EgPixel(point, color)))?;

                if cfg!(feature = "metrics") || inkpaper_trace::__private::enabled() {
                    accepted += 1;
                }
            }

            record_coverage_trace(samples, accepted);

            #[cfg(feature = "metrics")]
            report.record_coverage_bitmap(samples, accepted);

            #[cfg(not(feature = "metrics"))]
            let _ = report;

            Ok(())
        }
    }
}

#[inline(always)]
fn record_coverage_trace(samples: u64, accepted: u64) {
    inkpaper_trace::counter!(target: "ui.coverage", "bitmaps", 1u32);
    inkpaper_trace::counter!(target: "ui.coverage", "samples", samples, unit: "pixels");
    inkpaper_trace::counter!(target: "ui.coverage", "accepted", accepted, unit: "pixels");
}

fn coverage_point(origin: Point, width: usize, index: usize) -> Option<EgPoint> {
    if width == 0 {
        return None;
    }

    let x = i32::try_from(index % width).ok()?;
    let y = i32::try_from(index / width).ok()?;

    Some(EgPoint::new(
        origin.x.get().saturating_add(x),
        origin.y.get().saturating_add(y),
    ))
}

fn point_in_rect(point: EgPoint, rect: Rect) -> bool {
    point.x >= rect.x().get()
        && point.y >= rect.y().get()
        && point.x < rect.right().get()
        && point.y < rect.bottom().get()
}

/// whether a pixel with this coverage is inked in binary output
#[inline]
pub fn inks(coverage: u8, min_coverage: u8) -> bool {
    coverage != 0 && coverage >= min_coverage
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_colors_quantize_to_four_native_levels() {
        assert_eq!(color_to_gray2(Color::BLACK).luma(), 0);
        assert_eq!(color_to_gray2(Color::RED).luma(), 1);
        assert_eq!(color_to_gray2(Color::rgb(170, 170, 170)).luma(), 2);
        assert_eq!(color_to_gray2(Color::WHITE).luma(), 3);
    }

    #[test]
    fn gray2_levels_expand_to_even_luminance_steps() {
        assert_eq!(gray2_luminance(Gray2::new(0)), Luminance::new(0));
        assert_eq!(gray2_luminance(Gray2::new(1)), Luminance::new(85));
        assert_eq!(gray2_luminance(Gray2::new(2)), Luminance::new(170));
        assert_eq!(gray2_luminance(Gray2::new(3)), Luminance::new(255));
    }

    #[test]
    fn full_coverage_does_not_read_or_blend_background() {
        assert_eq!(
            alpha_blend_gray2(Color::BLACK, Gray2::new(3), u8::MAX),
            Gray2::new(0)
        );
    }
}
