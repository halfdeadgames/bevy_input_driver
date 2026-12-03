//! Comparing a screenshot with its baseline, and drawing the difference.

use image::{Rgba, RgbaImage};

/// How many pixels differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Difference {
    /// Pixels where some channel differs by more than the threshold.
    pub differing: u64,
    /// All pixels.
    pub total: u64,
}

impl Difference {
    /// `differing` divided by `total`; 0 for an image with no pixels.
    pub fn fraction(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.differing as f64 / self.total as f64
        }
    }
}

/// The result of comparing two images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    /// The images have different sizes, so no pixel compare is possible.
    SizeMismatch {
        /// Width and height of the baseline.
        baseline: (u32, u32),
        /// Width and height of the new screenshot.
        actual: (u32, u32),
    },
    /// Same size; here is how many pixels differ.
    Compared(Difference),
}

fn pixels_differ(baseline: Rgba<u8>, actual: Rgba<u8>, threshold: u8) -> bool {
    baseline
        .0
        .iter()
        .zip(actual.0.iter())
        .any(|(first, second)| first.abs_diff(*second) > threshold)
}

/// Compares RGBA8 pixels. A pixel differs when any channel differs by more than `threshold`.
pub fn compare(baseline: &RgbaImage, actual: &RgbaImage, threshold: u8) -> Comparison {
    if baseline.dimensions() != actual.dimensions() {
        return Comparison::SizeMismatch {
            baseline: baseline.dimensions(),
            actual: actual.dimensions(),
        };
    }
    let differing = baseline
        .pixels()
        .zip(actual.pixels())
        .filter(|(first, second)| pixels_differ(**first, **second, threshold))
        .count() as u64;
    Comparison::Compared(Difference {
        differing,
        total: u64::from(baseline.width()) * u64::from(baseline.height()),
    })
}

/// The picture of a difference: differing pixels bright red, the others the baseline turned
/// gray and dimmed to about a third. Both images must have the same size.
pub fn diff_image(baseline: &RgbaImage, actual: &RgbaImage, threshold: u8) -> RgbaImage {
    RgbaImage::from_fn(baseline.width(), baseline.height(), |x, y| {
        let before = *baseline.get_pixel(x, y);
        if pixels_differ(before, *actual.get_pixel(x, y), threshold) {
            return Rgba([255, 0, 0, 255]);
        }
        let [red, green, blue, _] = before.0;
        let gray = (u32::from(red) * 299 + u32::from(green) * 587 + u32::from(blue) * 114) / 1000;
        let dimmed = u8::try_from(gray / 3).unwrap_or(u8::MAX);
        Rgba([dimmed, dimmed, dimmed, 255])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: u32, height: u32, color: [u8; 4]) -> RgbaImage {
        RgbaImage::from_pixel(width, height, Rgba(color))
    }

    #[test]
    fn equal_images_have_no_differing_pixels() {
        let image = solid(4, 4, [10, 20, 30, 255]);
        assert_eq!(
            compare(&image, &image.clone(), 0),
            Comparison::Compared(Difference {
                differing: 0,
                total: 16
            })
        );
    }

    #[test]
    fn a_channel_within_the_threshold_counts_as_equal() {
        let baseline = solid(2, 2, [100, 100, 100, 255]);
        let mut actual = baseline.clone();
        actual.put_pixel(0, 0, Rgba([102, 98, 100, 255]));
        let Comparison::Compared(within) = compare(&baseline, &actual, 2) else {
            panic!("same size");
        };
        assert_eq!(within.differing, 0);
        let Comparison::Compared(beyond) = compare(&baseline, &actual, 1) else {
            panic!("same size");
        };
        assert_eq!(beyond.differing, 1);
    }

    #[test]
    fn the_alpha_channel_is_compared_too() {
        let baseline = solid(1, 1, [0, 0, 0, 255]);
        let actual = solid(1, 1, [0, 0, 0, 100]);
        let Comparison::Compared(difference) = compare(&baseline, &actual, 2) else {
            panic!("same size");
        };
        assert_eq!(difference.differing, 1);
    }

    #[test]
    fn the_fraction_is_differing_over_total() {
        let baseline = solid(10, 10, [0, 0, 0, 255]);
        let mut actual = baseline.clone();
        for x in 0..5 {
            actual.put_pixel(x, 0, Rgba([255, 255, 255, 255]));
        }
        let Comparison::Compared(difference) = compare(&baseline, &actual, 2) else {
            panic!("same size");
        };
        assert_eq!(difference.differing, 5);
        assert_eq!(difference.total, 100);
        assert!((difference.fraction() - 0.05).abs() < 1e-12);
    }

    #[test]
    fn an_empty_image_has_fraction_zero() {
        let difference = Difference {
            differing: 0,
            total: 0,
        };
        assert_eq!(difference.fraction(), 0.0);
    }

    #[test]
    fn different_sizes_are_reported_with_both_sizes() {
        let first = solid(4, 3, [0, 0, 0, 255]);
        let second = solid(5, 3, [0, 0, 0, 255]);
        assert_eq!(
            compare(&first, &second, 2),
            Comparison::SizeMismatch {
                baseline: (4, 3),
                actual: (5, 3)
            }
        );
    }

    #[test]
    fn the_diff_image_is_red_where_pixels_differ_and_dim_gray_elsewhere() {
        let baseline = solid(2, 1, [90, 90, 90, 255]);
        let mut actual = baseline.clone();
        actual.put_pixel(1, 0, Rgba([200, 90, 90, 255]));
        let diff = diff_image(&baseline, &actual, 2);
        assert_eq!(diff.get_pixel(1, 0), &Rgba([255, 0, 0, 255]));
        assert_eq!(diff.get_pixel(0, 0), &Rgba([30, 30, 30, 255]));
    }
}
