//! Screenshot requests and saving.

use std::{fmt, fs, io, path::Path};

use bevy::{
    image::Image,
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
    window::PrimaryWindow,
};

use crate::{
    plugin::DriverSettings,
    render_readiness::RenderReadiness,
    report::RunReport,
    status::{DriverStatus, SavedScreenshot, failed_pipelines_text},
};

/// Why a captured screenshot could not be written.
#[derive(Debug)]
pub enum ScreenshotSaveError {
    /// The region cannot be cut out of the captured window.
    Crop(String),
    /// The parent folder could not be created.
    CreateFolder(io::Error),
    /// The captured pixels are in a format that cannot be converted to an image file.
    ConvertImage(String),
    /// Encoding or writing the image file failed.
    WriteFile(String),
}

impl fmt::Display for ScreenshotSaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Crop(source) => write!(formatter, "cannot crop: {source}"),
            Self::CreateFolder(source) => write!(formatter, "cannot create folder: {source}"),
            Self::ConvertImage(source) => write!(formatter, "cannot convert image: {source}"),
            Self::WriteFile(source) => write!(formatter, "cannot write file: {source}"),
        }
    }
}

impl std::error::Error for ScreenshotSaveError {}

/// The part of the window a screenshot keeps.
///
/// The rectangle is fixed when the command runs (a UI node's rectangle is read then, not when the
/// capture completes). Only the window edge clips it: a parent node's clipping and scroll
/// containers are ignored.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenshotCrop {
    /// `[x, y, width, height]` in logical pixels, origin top left.
    pub rectangle: [f32; 4],
    /// Logical pixels added on every side of `rectangle` before clipping to the window.
    pub padding: f32,
}

/// The primary window as it was when the screenshot was requested.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WindowSnapshot {
    logical_size: [f32; 2],
    scale_factor: f32,
}

impl WindowSnapshot {
    fn of_primary_window(world: &mut World) -> Result<Self, String> {
        let window = world
            .query_filtered::<&Window, With<PrimaryWindow>>()
            .single(world)
            .map_err(|_| "there is no single primary window".to_owned())?;
        Ok(Self {
            logical_size: [window.width(), window.height()],
            scale_factor: window.scale_factor(),
        })
    }

    /// Why a capture of `image_size` pixels cannot be the window this snapshot was taken of.
    fn mismatch(&self, image_size: [u32; 2]) -> Option<String> {
        if let Some(problem) = minimized_capture_problem(image_size) {
            return Some(problem);
        }
        let [width, height] = self.logical_size;
        let differs =
            |logical: f32, actual: u32| (logical * self.scale_factor - actual as f32).abs() > 1.0;
        (differs(width, image_size[0]) || differs(height, image_size[1])).then(|| {
            "the window changed size between the screenshot request and the capture".to_owned()
        })
    }
}

// A window minimized after the request is captured as 1 by 1 (or 0 by 0) pixels.
fn minimized_capture_problem(image_size: [u32; 2]) -> Option<String> {
    (image_size[0] <= 1 && image_size[1] <= 1).then(|| {
        format!(
            "the capture is {} by {} pixels; the window was probably minimized after the \
             screenshot was requested",
            image_size[0], image_size[1]
        )
    })
}

/// What [`plan_crop`] decided to cut out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropPlan {
    /// `[x, y, width, height]` in logical pixels after padding and clipping to the window.
    pub region: [f32; 4],
    /// `[x, y, width, height]` in pixels of the captured image, rounded outward.
    pub pixels: [u32; 4],
    /// True when padding or the rectangle reached outside the window and was cut to fit.
    pub clipped: bool,
}

fn non_finite_problem(crop: &ScreenshotCrop) -> Option<String> {
    let [x, y, width, height] = crop.rectangle;
    (!crop.rectangle.iter().all(|value| value.is_finite()) || !crop.padding.is_finite()).then(
        || {
            format!(
                "the region [{x}, {y}, {width}, {height}] (padding {}) holds a value that is not a \
             finite number",
                crop.padding
            )
        },
    )
}

/// Pads `crop` on every side, clips it to the window, and converts it to whole pixels of the
/// captured image, rounding outward.
///
/// `window_size` is the window's logical size, `scale_factor` converts logical to physical
/// pixels, and `image_size` is the captured image in pixels.
///
/// # Errors
///
/// Returns a plain message when the rectangle or padding holds a value that is not a finite
/// number, or when nothing of the padded region is inside the window.
pub fn plan_crop(
    crop: &ScreenshotCrop,
    window_size: [f32; 2],
    scale_factor: f32,
    image_size: [u32; 2],
) -> Result<CropPlan, String> {
    if let Some(problem) = non_finite_problem(crop) {
        return Err(problem);
    }
    let [x, y, width, height] = crop.rectangle;
    let left = x - crop.padding;
    let top = y - crop.padding;
    let right = x + width + crop.padding;
    let bottom = y + height + crop.padding;
    let kept_left = left.max(0.0);
    let kept_top = top.max(0.0);
    let kept_right = right.min(window_size[0]);
    let kept_bottom = bottom.min(window_size[1]);
    if kept_right <= kept_left || kept_bottom <= kept_top {
        return Err(format!(
            "the region [{left}, {top}, {}, {}] (after padding) is outside the {} by {} window",
            right - left,
            bottom - top,
            window_size[0],
            window_size[1]
        ));
    }
    // Converting pixels to logical and back leaves float noise such as 600.00006, which `ceil`
    // would turn into one extra pixel, so values are snapped to 1/1000 of a pixel first.
    let to_pixels = |logical: f32, limit: u32, round_up: bool| {
        let physical = (logical * scale_factor * 1000.0).round() / 1000.0;
        let rounded = if round_up {
            physical.ceil()
        } else {
            physical.floor()
        };
        (rounded as u32).min(limit)
    };
    let pixel_left = to_pixels(kept_left, image_size[0], false);
    let pixel_top = to_pixels(kept_top, image_size[1], false);
    let pixel_right = to_pixels(kept_right, image_size[0], true);
    let pixel_bottom = to_pixels(kept_bottom, image_size[1], true);
    if pixel_right <= pixel_left || pixel_bottom <= pixel_top {
        return Err(format!(
            "the region is empty in the {} by {} pixel capture",
            image_size[0], image_size[1]
        ));
    }
    Ok(CropPlan {
        region: [
            kept_left,
            kept_top,
            kept_right - kept_left,
            kept_bottom - kept_top,
        ],
        pixels: [
            pixel_left,
            pixel_top,
            pixel_right - pixel_left,
            pixel_bottom - pixel_top,
        ],
        clipped: left < 0.0 || top < 0.0 || right > window_size[0] || bottom > window_size[1],
    })
}

/// What a finished `screenshot` command reports as its result value: `{"path": <path as given>,
/// "region": {"x", "y", "width", "height"} or null, "clipped": bool}`.
///
/// The region is in logical window pixels after padding and clipping, like
/// [`DriverStatus::screenshots_saved`], and null for a full-window capture. With no window size
/// (no primary window) the padded rectangle is reported unclipped.
#[must_use]
pub fn screenshot_result_value(
    path: &str,
    crop: Option<&ScreenshotCrop>,
    window_size: Option<[f32; 2]>,
) -> serde_json::Value {
    let Some(crop) = crop else {
        return serde_json::json!({"path": path, "region": null, "clipped": false});
    };
    let [x, y, width, height] = crop.rectangle;
    let left = x - crop.padding;
    let top = y - crop.padding;
    let right = x + width + crop.padding;
    let bottom = y + height + crop.padding;
    let (kept, clipped) = match window_size {
        Some([window_width, window_height]) => {
            let kept = [
                left.max(0.0),
                top.max(0.0),
                right.min(window_width),
                bottom.min(window_height),
            ];
            let clipped = left < 0.0 || top < 0.0 || right > window_width || bottom > window_height;
            if kept[2] <= kept[0] || kept[3] <= kept[1] {
                ([left, top, right, bottom], true)
            } else {
                (kept, clipped)
            }
        }
        None => ([left, top, right, bottom], false),
    };
    serde_json::json!({
        "path": path,
        "region": {
            "x": kept[0],
            "y": kept[1],
            "width": kept[2] - kept[0],
            "height": kept[3] - kept[1],
        },
        "clipped": clipped,
    })
}

/// Queues a primary window capture and records it as pending.
///
/// When the capture arrives, the image is saved to `path` (the format follows the file
/// extension, so use `.png`) and [`DriverStatus`] is updated with the result. When the process was
/// started with `--drive-screenshot-dir <dir>`, a relative `path` is saved under `<dir>`; the
/// status still names the path as given. With a `crop`, only
/// that part of the window is saved, and [`DriverStatus::screenshots_saved`] records what was
/// kept; a region with nothing inside the window or with a value that is not a finite number, or a
/// capture whose size no longer matches the window as it was when this was called, records an
/// error and writes no file. A full-window capture is saved at whatever size arrives, unless the
/// window was minimized in the meantime (a 1 by 1 capture), which records an error and writes no
/// file.
///
/// With `--drive-screenshot-dir`, a relative `path` that holds a `..` part is refused (an error is
/// recorded and nothing is written), so a screenshot cannot leave the folder; an absolute `path`
/// is still allowed. A `path` that ends up with no file on disk (such as a device name like `NUL`
/// on older Windows versions) records an error.
///
/// While [`DriverStatus::window_minimized`] is true, nothing is captured and an error is
/// recorded instead.
pub fn request_screenshot(
    commands: &mut Commands,
    status: &mut DriverStatus,
    path: String,
    crop: Option<ScreenshotCrop>,
) {
    // On Windows, capturing a 0 by 0 window breaks it for good: later captures are 1 by 1 images.
    if status.window_minimized {
        status.note_screenshot_failed(&path, "window is minimized, skipped");
        return;
    }
    let line = status.active_origin().and_then(|origin| origin.line);
    status.pending_screenshots.push(path.clone());
    // A world command, so the window's size is read at the moment the capture is queued.
    commands.queue(move |world: &mut World| {
        world.init_resource::<RunReport>();
        let report = world.resource::<RunReport>();
        let file = report.screenshot_file(&path);
        if let Some(problem) = report.screenshot_path_problem(&path) {
            world
                .resource_mut::<DriverStatus>()
                .note_screenshot_failed(&path, problem);
            return;
        }
        let window = match WindowSnapshot::of_primary_window(world) {
            Ok(snapshot) => snapshot,
            Err(problem) => {
                world
                    .resource_mut::<DriverStatus>()
                    .note_screenshot_failed(&path, &problem);
                return;
            }
        };
        world.spawn(Screenshot::primary_window()).observe(
            move |captured: On<ScreenshotCaptured>,
                  mut status: ResMut<DriverStatus>,
                  mut report: ResMut<RunReport>,
                  readiness: Option<Res<RenderReadiness>>,
                  settings: Option<Res<DriverSettings>>| {
                // Read now, so the count is the one the image was drawn under.
                let blank_risk = pipelines_that_risk_a_blank_image(
                    readiness.as_deref(),
                    settings.is_some_and(|settings| settings.allow_failed_pipelines),
                );
                match save_captured(&captured.image, &file, crop.as_ref(), &window) {
                    Ok(saved) => {
                        status.note_screenshot_saved(SavedScreenshot {
                            path: path.clone(),
                            ..saved
                        });
                        report.note_screenshot_written(&path, &file, line);
                        note_blank_risk(&mut status, &path, blank_risk);
                    }
                    Err(problem) => {
                        let message = if blank_risk > 0 {
                            format!("{problem}; {}", failed_pipelines_text(blank_risk))
                        } else {
                            problem.to_string()
                        };
                        status.note_screenshot_failed(&path, &message);
                    }
                }
            },
        );
    });
}

// How many failed pipelines make this screenshot count as failed; 0 when none do.
fn pipelines_that_risk_a_blank_image(
    readiness: Option<&RenderReadiness>,
    allow_failed_pipelines: bool,
) -> usize {
    if allow_failed_pipelines {
        return 0;
    }
    readiness.map_or(0, RenderReadiness::failed_pipelines)
}

// A saved image still counts as failed once when its pipelines failed.
fn note_blank_risk(status: &mut DriverStatus, path: &str, blank_risk: usize) {
    if blank_risk > 0 {
        status.note_screenshot_with_failed_pipelines(path, blank_risk);
    }
}

fn save_captured(
    image: &Image,
    path: &Path,
    crop: Option<&ScreenshotCrop>,
    window: &WindowSnapshot,
) -> Result<SavedScreenshot, ScreenshotSaveError> {
    let image_size = [image.width(), image.height()];
    // A full capture has no coordinates to keep right, so only a crop is refused after a resize,
    // which the GPU surface can lag by a frame or two.
    let problem = match crop {
        Some(_) => window.mismatch(image_size).map(ScreenshotSaveError::Crop),
        None => minimized_capture_problem(image_size).map(ScreenshotSaveError::WriteFile),
    };
    if let Some(problem) = problem {
        return Err(problem);
    }
    // Planned before anything is written, so a region outside the window leaves no file.
    let plan = crop
        .map(|crop| {
            plan_crop(crop, window.logical_size, window.scale_factor, image_size)
                .map_err(ScreenshotSaveError::Crop)
        })
        .transpose()?;
    let saved_size = save_image(image.clone(), path, plan.as_ref())?;
    Ok(SavedScreenshot {
        path: String::new(),
        image_size: saved_size,
        region: plan.as_ref().map(|plan| plan.region),
        clipped: plan.is_some_and(|plan| plan.clipped),
    })
}

fn save_image(
    image: Image,
    path: &Path,
    plan: Option<&CropPlan>,
) -> Result<[u32; 2], ScreenshotSaveError> {
    if let Some(folder) = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
    {
        fs::create_dir_all(folder).map_err(ScreenshotSaveError::CreateFolder)?;
    }
    let mut dynamic_image = image
        .try_into_dynamic()
        .map_err(|source| ScreenshotSaveError::ConvertImage(source.to_string()))?;
    if let Some(plan) = plan {
        let [x, y, width, height] = plan.pixels;
        dynamic_image = dynamic_image.crop_imm(x, y, width, height);
    }
    let saved_size = [dynamic_image.width(), dynamic_image.height()];
    dynamic_image
        .to_rgb8()
        .save(path)
        .map_err(|source| ScreenshotSaveError::WriteFile(source.to_string()))?;
    if !path.is_file() {
        return Err(ScreenshotSaveError::WriteFile(
            "no file was written; Windows reserves names such as CON, NUL, and AUX for devices"
                .to_owned(),
        ));
    }
    Ok(saved_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_screenshot_with_failed_pipelines_counts_once() {
        let mut status = DriverStatus::default();
        status.pending_screenshots.push("shots/menu.png".to_owned());
        let saved = SavedScreenshot {
            path: "shots/menu.png".to_owned(),
            image_size: [2, 2],
            region: None,
            clipped: false,
        };
        status.note_screenshot_saved(saved.clone());
        note_blank_risk(&mut status, "shots/menu.png", 2);
        assert_eq!(status.screenshots_failed, 1);
        assert_eq!(status.screenshots_saved, vec![saved]);
        assert_eq!(
            status.errors,
            vec![format!(
                "screenshot shots/menu.png: {}",
                failed_pipelines_text(2)
            )]
        );
        assert!(status.errors[0].starts_with(
            "screenshot shots/menu.png: 2 pipelines failed to compile, so the image may be blank"
        ));
        assert!(
            status.errors[0]
                .ends_with("set InputDriverPlugin::allow_failed_pipelines to accept this")
        );
    }

    #[test]
    fn allowed_or_absent_failures_count_nothing() {
        let mut status = DriverStatus::default();
        let readiness = RenderReadiness::default();
        assert_eq!(pipelines_that_risk_a_blank_image(Some(&readiness), true), 0);
        assert_eq!(pipelines_that_risk_a_blank_image(None, false), 0);
        note_blank_risk(&mut status, "shots/menu.png", 0);
        assert_eq!(status.screenshots_failed, 0);
        assert!(status.errors.is_empty());
    }

    fn screenshots_requested_with(mut status: DriverStatus) -> (DriverStatus, usize) {
        let mut world = World::new();
        world.spawn((Window::default(), PrimaryWindow));
        request_screenshot(
            &mut world.commands(),
            &mut status,
            "shot.png".to_owned(),
            None,
        );
        world.flush();
        let capture_count = world.query::<&Screenshot>().iter(&world).count();
        (status, capture_count)
    }

    #[test]
    fn minimized_window_skips_the_capture_and_records_an_error() {
        let (status, capture_count) = screenshots_requested_with(DriverStatus {
            window_minimized: true,
            ..default()
        });
        assert_eq!(capture_count, 0);
        assert!(status.pending_screenshots.is_empty());
        assert_eq!(
            status.errors,
            vec!["screenshot shot.png: window is minimized, skipped".to_owned()]
        );
    }

    #[test]
    fn visible_window_queues_a_capture() {
        let (status, capture_count) = screenshots_requested_with(DriverStatus::default());
        assert_eq!(capture_count, 1);
        assert_eq!(status.pending_screenshots, vec!["shot.png".to_owned()]);
        assert!(status.errors.is_empty());
    }

    // A 200 by 100 logical window captured at `scale_factor`.
    fn plan(rectangle: [f32; 4], padding: f32, scale_factor: f32) -> Result<CropPlan, String> {
        let image_size = [
            (200.0 * scale_factor).round() as u32,
            (100.0 * scale_factor).round() as u32,
        ];
        plan_crop(
            &ScreenshotCrop { rectangle, padding },
            [200.0, 100.0],
            scale_factor,
            image_size,
        )
    }

    fn planned(rectangle: [f32; 4], padding: f32, scale_factor: f32) -> CropPlan {
        plan(rectangle, padding, scale_factor).expect("the region is inside the window")
    }

    #[test]
    fn a_region_inside_the_window_is_kept_as_it_is() {
        let result = planned([10.0, 10.0, 50.0, 20.0], 0.0, 1.0);
        assert_eq!(result.region, [10.0, 10.0, 50.0, 20.0]);
        assert_eq!(result.pixels, [10, 10, 50, 20]);
        assert!(!result.clipped);
    }

    #[test]
    fn padding_grows_every_side_and_a_scale_factor_of_two_doubles_the_pixels() {
        let result = planned([10.0, 10.0, 50.0, 20.0], 5.0, 2.0);
        assert_eq!(result.region, [5.0, 5.0, 60.0, 30.0]);
        assert_eq!(result.pixels, [10, 10, 120, 60]);
        assert!(!result.clipped);
    }

    #[test]
    fn a_scale_factor_of_one_and_a_half_rounds_outward() {
        // 1.5 to 6.0 physical pixels: the left edge rounds down and the right edge is exact.
        let result = planned([1.0, 1.0, 3.0, 3.0], 0.0, 1.5);
        assert_eq!(result.pixels, [1, 1, 5, 5]);
        // 1.5 to 5.25 and 1.5 to 5.25: the right and bottom edges round up to 6.
        let result = planned([1.0, 1.0, 2.5, 2.5], 0.0, 1.5);
        assert_eq!(result.pixels, [1, 1, 5, 5]);
    }

    #[test]
    fn each_window_edge_clips_and_reports_it() {
        let cases = [
            ([-10.0, 10.0, 30.0, 20.0], [0.0, 10.0, 20.0, 20.0]),
            ([10.0, -10.0, 30.0, 30.0], [10.0, 0.0, 30.0, 20.0]),
            ([180.0, 10.0, 40.0, 20.0], [180.0, 10.0, 20.0, 20.0]),
            ([10.0, 90.0, 30.0, 30.0], [10.0, 90.0, 30.0, 10.0]),
        ];
        for (rectangle, expected) in cases {
            let result = planned(rectangle, 0.0, 1.0);
            assert_eq!(result.region, expected, "{rectangle:?}");
            assert!(result.clipped, "{rectangle:?}");
        }
    }

    #[test]
    fn padding_past_the_window_edge_counts_as_clipped() {
        let result = planned([0.0, 0.0, 50.0, 50.0], 5.0, 1.0);
        assert_eq!(result.region, [0.0, 0.0, 55.0, 55.0]);
        assert!(result.clipped);
    }

    #[test]
    fn float_noise_after_a_round_trip_does_not_add_a_pixel() {
        for (scale_factor, width) in [(1.0, 600.000_06), (1.25, 480.000_05)] {
            let crop = ScreenshotCrop {
                rectangle: [0.0, 0.0, width, 100.0],
                padding: 0.0,
            };
            let window = [1000.0, 400.0];
            let image = [
                (1000.0 * scale_factor) as u32,
                (400.0 * scale_factor) as u32,
            ];
            let result = plan_crop(&crop, window, scale_factor, image).expect("inside the window");
            assert_eq!(result.pixels[2], 600, "scale {scale_factor}");
        }
    }

    #[test]
    fn a_capture_that_does_not_fit_the_window_snapshot_is_refused() {
        let snapshot = WindowSnapshot {
            logical_size: [200.0, 100.0],
            scale_factor: 1.5,
        };
        assert_eq!(snapshot.mismatch([300, 150]), None);
        assert_eq!(snapshot.mismatch([301, 149]), None);
        let resized = snapshot.mismatch([400, 150]).expect("the width differs");
        assert!(resized.contains("window changed size"), "{resized}");
        let minimized = snapshot.mismatch([1, 1]).expect("a 1 by 1 capture");
        assert!(minimized.contains("minimized"), "{minimized}");
        assert!(snapshot.mismatch([0, 0]).is_some());
    }

    #[test]
    fn the_result_value_names_the_path_and_the_kept_region() {
        let full = screenshot_result_value("shot.png", None, Some([200.0, 100.0]));
        assert_eq!(
            full,
            serde_json::json!({"path": "shot.png", "region": null, "clipped": false})
        );
        let crop = ScreenshotCrop {
            rectangle: [10.0, 10.0, 50.0, 20.0],
            padding: 0.0,
        };
        let inside = screenshot_result_value("a.png", Some(&crop), Some([200.0, 100.0]));
        assert_eq!(
            inside,
            serde_json::json!({
                "path": "a.png",
                "region": {"x": 10.0, "y": 10.0, "width": 50.0, "height": 20.0},
                "clipped": false,
            })
        );
        let edge = ScreenshotCrop {
            rectangle: [180.0, 10.0, 40.0, 20.0],
            padding: 0.0,
        };
        let clipped = screenshot_result_value("b.png", Some(&edge), Some([200.0, 100.0]));
        assert_eq!(
            clipped["region"],
            serde_json::json!({"x": 180.0, "y": 10.0, "width": 20.0, "height": 20.0})
        );
        assert_eq!(clipped["clipped"], true);
    }

    #[test]
    fn a_region_with_a_value_that_is_not_finite_is_an_error() {
        for rectangle in [
            [f32::NAN, 0.0, 10.0, 10.0],
            [0.0, 0.0, f32::INFINITY, 10.0],
            [0.0, f32::NEG_INFINITY, 10.0, 10.0],
        ] {
            let problem = plan(rectangle, 0.0, 1.0).expect_err("not a finite region");
            assert!(problem.contains("not a finite number"), "{problem}");
        }
        let problem = plan([0.0, 0.0, 10.0, 10.0], f32::NAN, 1.0).expect_err("padding is NaN");
        assert!(problem.contains("not a finite number"), "{problem}");
    }

    #[test]
    fn a_full_capture_of_a_minimized_window_is_refused_and_writes_no_file() {
        let snapshot = WindowSnapshot {
            logical_size: [200.0, 100.0],
            scale_factor: 1.0,
        };
        let path = std::env::temp_dir().join("bevy_input_driver_minimized_full_capture.png");
        let problem = save_captured(&Image::default(), &path, None, &snapshot)
            .expect_err("a 1 by 1 capture of a 200 by 100 window");
        assert!(problem.to_string().contains("minimized"), "{problem}");
        assert!(!path.exists());
    }

    #[test]
    fn a_cropped_capture_records_its_region_size_and_clipping() {
        use bevy::asset::RenderAssetUsages;
        use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

        let snapshot = WindowSnapshot {
            logical_size: [4.0, 3.0],
            scale_factor: 1.0,
        };
        let image = Image::new_fill(
            Extent3d {
                width: 4,
                height: 3,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            &[0, 0, 0, 255],
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::default(),
        );
        let crop = ScreenshotCrop {
            rectangle: [-1.0, 1.0, 3.0, 1.0],
            padding: 0.0,
        };
        let path = std::env::temp_dir().join("bevy_input_driver_cropped_capture.png");
        let saved = save_captured(&image, &path, Some(&crop), &snapshot);
        let _ = fs::remove_file(&path);
        let saved = saved.expect("a crop partly inside the window is saved");
        assert_eq!(saved.region, Some([0.0, 1.0, 2.0, 1.0]));
        assert_eq!(saved.image_size, [2, 1]);
        assert!(saved.clipped);
    }

    #[test]
    fn a_full_capture_after_a_resize_is_still_saved() {
        use bevy::asset::RenderAssetUsages;
        use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

        let snapshot = WindowSnapshot {
            logical_size: [1.0, 1.0],
            scale_factor: 1.0,
        };
        let image = Image::new_fill(
            Extent3d {
                width: 4,
                height: 3,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            &[0, 0, 0, 255],
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::default(),
        );
        let path = std::env::temp_dir().join("bevy_input_driver_resized_full_capture.png");
        let saved = save_captured(&image, &path, None, &snapshot);
        let written = path.is_file();
        let _ = fs::remove_file(&path);
        let saved = saved.expect("a full capture is saved");
        assert_eq!(saved.image_size, [4, 3]);
        assert_eq!(saved.region, None);
        assert!(!saved.clipped);
        assert!(written);
    }

    #[test]
    fn a_save_into_a_missing_folder_writes_the_file() {
        let path = std::env::temp_dir().join("bevy_input_driver_no_such_folder/shot.png");
        let saved = save_image(Image::default(), &path, None);
        if let Some(folder) = path.parent() {
            let _ = fs::remove_dir_all(folder);
        }
        assert!(saved.is_ok());
    }

    #[test]
    fn a_region_with_nothing_inside_the_window_is_an_error() {
        for rectangle in [
            [300.0, 10.0, 20.0, 20.0],
            [-20.0, 0.0, 20.0, 20.0],
            [10.0, 100.0, 20.0, 20.0],
        ] {
            let problem = plan(rectangle, 0.0, 1.0).expect_err("nothing is inside the window");
            assert!(
                problem.contains("outside the 200 by 100 window"),
                "{problem}"
            );
        }
        let problem = plan([-30.0, 10.0, 20.0, 20.0], 5.0, 2.0).expect_err("padding is too small");
        assert!(problem.contains("after padding"), "{problem}");
    }
}
