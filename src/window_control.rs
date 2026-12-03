//! Asking Bevy to minimize, restore, or resize the primary window.

use bevy::{ecs::query::QuerySingleError, prelude::*, window::PrimaryWindow};

use crate::{
    commands::MAXIMUM_WINDOW_SIZE,
    status::{FailedOperation, note_operation_failure_in_world},
};

const WINDOW_SIZE_ARGUMENT: &str = "--drive-window-size";

fn parse_window_size_value(value: &str) -> Result<(u32, u32), String> {
    let unusable = |reason: String| {
        format!(
            "{WINDOW_SIZE_ARGUMENT} value {value:?} is not usable: {reason}; the window keeps \
             its own size"
        )
    };
    let shape = "write it as WIDTHxHEIGHT in whole pixels, such as 1280x720";
    let (width_text, height_text) = value
        .split_once(['x', 'X'])
        .ok_or_else(|| unusable(shape.to_owned()))?;
    let width = width_text
        .parse::<u32>()
        .map_err(|_| unusable(shape.to_owned()))?;
    let height = height_text
        .parse::<u32>()
        .map_err(|_| unusable(shape.to_owned()))?;
    let usable = |size: u32| (1..=MAXIMUM_WINDOW_SIZE as u32).contains(&size);
    if !usable(width) || !usable(height) {
        return Err(unusable(format!(
            "width and height must be whole numbers from 1 to {MAXIMUM_WINDOW_SIZE}, got {width} by {height}"
        )));
    }
    Ok((width, height))
}

/// Finds the window size in process arguments, as `--drive-window-size WxH` or
/// `--drive-window-size=WxH`, in logical pixels. The last occurrence wins, so an earlier bad
/// value is ignored when a later flag is good.
///
/// # Errors
///
/// Returns a message naming the value when the last flag has no value, is not `WIDTHxHEIGHT`, or
/// is outside the limits of the `resize` command.
pub(crate) fn window_size_from_arguments(
    arguments: impl IntoIterator<Item = String>,
) -> Result<Option<(u32, u32)>, String> {
    let mut arguments = arguments.into_iter();
    let mut last = Ok(None);
    while let Some(argument) = arguments.next() {
        if argument == WINDOW_SIZE_ARGUMENT {
            last = match arguments.next() {
                Some(value) => parse_window_size_value(&value).map(Some),
                None => Err(format!(
                    "{WINDOW_SIZE_ARGUMENT} needs a size after it, such as 1280x720; the window \
                     keeps its own size"
                )),
            };
        } else if let Some(value) = argument.strip_prefix("--drive-window-size=") {
            last = parse_window_size_value(value).map(Some);
        }
    }
    last
}

/// Sets the primary window's logical size and fixes its scale factor at 1, so screenshots are
/// exactly `width` by `height` pixels. Returns false when there is no primary window.
///
/// Call it before the operating system window exists, so the window is created at that size.
pub(crate) fn set_primary_window_size(world: &mut World, width: u32, height: u32) -> bool {
    let mut primary_windows = world.query_filtered::<&mut Window, With<PrimaryWindow>>();
    let Ok(mut window) = primary_windows.single_mut(world) else {
        return false;
    };
    window.resolution.set_scale_factor_override(Some(1.0));
    window.resolution.set(width as f32, height as f32);
    true
}

/// Applies `--drive-window-size` from the process arguments. A bad flag is reported at startup
/// by the flag check, so here it counts as none.
pub(crate) fn apply_window_size_from_arguments(world: &mut World) {
    if let Ok(Some((width, height))) = window_size_from_arguments(std::env::args().skip(1))
        && !set_primary_window_size(world, width, height)
    {
        warn!(
            "input driver: --drive-window-size is ignored because the game has no primary window"
        );
    }
}

/// Warns when `--drive-window-size` was given to a game whose driver is idle, which ignores it.
pub(crate) fn warn_window_size_flag_when_idle() {
    if std::env::args().any(|argument| argument.starts_with(WINDOW_SIZE_ARGUMENT)) {
        warn!(
            "input driver: --drive-window-size is ignored because the driver is idle; pass --drive-script <path> or --drive-port <port> to use it"
        );
    }
}

/// What to ask of the primary window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowAction {
    /// Ask for the window to be minimized.
    Minimize,
    /// Ask for the window to be restored from minimized.
    Restore,
    /// Ask for the window to be resized, so winit resizes the operating system window.
    Resize {
        /// Logical width.
        width: f32,
        /// Logical height.
        height: f32,
    },
}

impl WindowAction {
    fn command_name(self) -> &'static str {
        match self {
            Self::Minimize => "window_minimize",
            Self::Restore => "window_restore",
            Self::Resize { .. } => "resize",
        }
    }

    fn apply_to(self, window: &mut Window) -> Result<(), String> {
        match self {
            Self::Minimize => window.set_minimized(true),
            Self::Restore => window.set_minimized(false),
            Self::Resize { width, height } => {
                let scale = window.resolution.scale_factor();
                if let Some(problem) = physical_size_problem(width, height, scale) {
                    return Err(problem);
                }
                window.resolution.set(width, height);
            }
        }
        Ok(())
    }
}

/// The logical size is already limited, but a high scale factor can still make the physical
/// window too large for the graphics surface.
fn physical_size_problem(width: f32, height: f32, scale: f32) -> Option<String> {
    let physical_width = width * scale;
    let physical_height = height * scale;
    (physical_width > MAXIMUM_WINDOW_SIZE || physical_height > MAXIMUM_WINDOW_SIZE).then(|| {
        format!(
            "{width} by {height} at scale {scale} is {physical_width} by {physical_height} \
             physical pixels, above the {MAXIMUM_WINDOW_SIZE} limit"
        )
    })
}

/// Queues a world command that changes the primary window. It only requests the change; the
/// operating system may apply it later or not at all.
pub fn queue_window_action(commands: &mut Commands, action: WindowAction) {
    commands.queue(move |world: &mut World| apply_window_action(world, action));
}

fn apply_window_action(world: &mut World, action: WindowAction) {
    let mut primary_windows = world.query_filtered::<&mut Window, With<PrimaryWindow>>();
    let problem = match primary_windows.single_mut(world) {
        Ok(mut window) => match action.apply_to(&mut window) {
            Ok(()) => return,
            Err(problem) => problem,
        },
        Err(QuerySingleError::NoEntities(_)) => "no primary window".to_owned(),
        Err(QuerySingleError::MultipleEntities(_)) => "more than one primary window".to_owned(),
    };
    note_operation_failure_in_world(
        world,
        FailedOperation::Window,
        action.command_name(),
        &problem,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::DriverStatus;

    fn world_with_status() -> World {
        let mut world = World::new();
        world.init_resource::<DriverStatus>();
        world
    }

    fn arguments(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn the_size_flag_is_read_in_both_forms() {
        assert_eq!(
            window_size_from_arguments(arguments(&["--drive-window-size", "1280x720"])),
            Ok(Some((1280, 720)))
        );
        assert_eq!(
            window_size_from_arguments(arguments(&["--drive-window-size=800X600"])),
            Ok(Some((800, 600)))
        );
        assert_eq!(
            window_size_from_arguments(arguments(&["--other"])),
            Ok(None)
        );
    }

    #[test]
    fn a_bad_size_names_the_value_and_the_last_flag_wins() {
        for bad in ["1280", "0x720", "9000x10", "axb", "10x", "-5x5"] {
            let problem = window_size_from_arguments(arguments(&["--drive-window-size", bad]))
                .expect_err("bad size");
            assert!(problem.contains(&format!("{bad:?}")), "{problem}");
        }
        let missing =
            window_size_from_arguments(arguments(&["--drive-window-size"])).expect_err("no value");
        assert!(missing.contains("needs a size"), "{missing}");
        assert_eq!(
            window_size_from_arguments(arguments(&[
                "--drive-window-size=axb",
                "--drive-window-size=64x48"
            ])),
            Ok(Some((64, 48)))
        );
        assert!(
            window_size_from_arguments(arguments(&[
                "--drive-window-size=64x48",
                "--drive-window-size=axb"
            ]))
            .is_err()
        );
    }

    #[test]
    fn setting_the_size_fixes_the_scale_factor_at_one() {
        let mut world = World::new();
        let window = world.spawn((Window::default(), PrimaryWindow)).id();
        assert!(set_primary_window_size(&mut world, 640, 360));
        let resolution = &world
            .get::<Window>(window)
            .expect("window exists")
            .resolution;
        assert_eq!(resolution.scale_factor(), 1.0);
        assert_eq!(
            (resolution.physical_width(), resolution.physical_height()),
            (640, 360)
        );
        assert!(!set_primary_window_size(&mut World::new(), 640, 360));
    }

    #[test]
    fn minimize_then_restore_sets_the_request() {
        let mut world = world_with_status();
        let window = world.spawn((Window::default(), PrimaryWindow)).id();

        apply_window_action(&mut world, WindowAction::Minimize);
        let request = world
            .get_mut::<Window>(window)
            .expect("window exists")
            .internal
            .take_minimize_request();
        assert_eq!(request, Some(true));

        apply_window_action(&mut world, WindowAction::Restore);
        let request = world
            .get_mut::<Window>(window)
            .expect("window exists")
            .internal
            .take_minimize_request();
        assert_eq!(request, Some(false));
        assert!(world.resource::<DriverStatus>().errors.is_empty());
    }

    #[test]
    fn resize_sets_the_logical_size() {
        let mut world = world_with_status();
        let window = world.spawn((Window::default(), PrimaryWindow)).id();

        apply_window_action(
            &mut world,
            WindowAction::Resize {
                width: 800.0,
                height: 600.0,
            },
        );

        let resolution = &world
            .get::<Window>(window)
            .expect("window exists")
            .resolution;
        assert_eq!((resolution.width(), resolution.height()), (800.0, 600.0));
        assert!(world.resource::<DriverStatus>().errors.is_empty());
    }

    #[test]
    fn physical_size_above_the_limit_is_described() {
        assert_eq!(
            physical_size_problem(8000.0, 6000.0, 1.5),
            Some(
                "8000 by 6000 at scale 1.5 is 12000 by 9000 physical pixels, above the 8192 limit"
                    .to_owned()
            )
        );
        assert_eq!(physical_size_problem(4096.0, 4096.0, 2.0), None);
    }

    #[test]
    fn resize_above_the_physical_limit_is_rejected_and_recorded() {
        let mut world = world_with_status();
        let mut window = Window::default();
        window.resolution.set_scale_factor_override(Some(1.5));
        let window = world.spawn((window, PrimaryWindow)).id();
        let before = world
            .get::<Window>(window)
            .map(|window| (window.resolution.width(), window.resolution.height()));

        apply_window_action(
            &mut world,
            WindowAction::Resize {
                width: 8000.0,
                height: 6000.0,
            },
        );

        let after = world
            .get::<Window>(window)
            .map(|window| (window.resolution.width(), window.resolution.height()));
        assert_eq!(before, after);
        assert_eq!(
            world.resource::<DriverStatus>().errors,
            vec![
                "resize: 8000 by 6000 at scale 1.5 is 12000 by 9000 physical pixels, above the \
                 8192 limit"
                    .to_owned()
            ]
        );
        assert_eq!(world.resource::<DriverStatus>().window_operations_failed, 1);
    }

    #[test]
    fn resize_without_a_primary_window_records_an_error() {
        let mut world = world_with_status();
        apply_window_action(
            &mut world,
            WindowAction::Resize {
                width: 800.0,
                height: 600.0,
            },
        );
        assert_eq!(
            world.resource::<DriverStatus>().errors,
            vec!["resize: no primary window".to_owned()]
        );
        assert_eq!(world.resource::<DriverStatus>().window_operations_failed, 1);
    }

    #[test]
    fn missing_primary_window_records_an_error() {
        let mut world = world_with_status();
        apply_window_action(&mut world, WindowAction::Minimize);
        apply_window_action(&mut world, WindowAction::Restore);
        let errors = &world.resource::<DriverStatus>().errors;
        assert_eq!(errors.len(), 2);
        assert!(errors[0].contains("window_minimize: no primary window"));
        assert!(errors[1].contains("window_restore: no primary window"));
        assert_eq!(world.resource::<DriverStatus>().window_operations_failed, 2);
    }

    #[test]
    fn two_primary_windows_are_named_in_the_error_and_left_alone() {
        let mut world = world_with_status();
        let first_window = world.spawn((Window::default(), PrimaryWindow)).id();
        world.spawn((Window::default(), PrimaryWindow));

        apply_window_action(&mut world, WindowAction::Minimize);

        let errors = &world.resource::<DriverStatus>().errors;
        assert_eq!(
            errors,
            &vec!["window_minimize: more than one primary window".to_owned()]
        );
        let request = world
            .get_mut::<Window>(first_window)
            .expect("window exists")
            .internal
            .take_minimize_request();
        assert_eq!(request, None);
    }
}
