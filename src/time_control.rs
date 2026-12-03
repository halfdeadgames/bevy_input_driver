//! Pausing, slowing, and single-stepping game time.

use std::{
    fmt,
    time::{Duration, TryFromFloatSecsError},
};

use bevy::{
    prelude::*,
    time::{Time, TimeUpdateStrategy, Virtual},
};

use crate::status::{DriverStatus, FailedOperation, note_operation_failure_in_world};

/// The largest `time_speed` factor. Bevy panics when the frame delta times the speed overflows a
/// `Duration`.
pub(crate) const MAXIMUM_SPEED_FACTOR: f32 = 1000.0;

/// The largest `time_fixed_step` length. A longer step makes `FixedUpdate` run too often in one
/// frame.
pub(crate) const MAXIMUM_FIXED_STEP_MILLISECONDS: f64 = 10_000.0;

/// The game's own `Time<Virtual>` settings, saved the first time the driver changes them so
/// `time_real` can give them back, and the pause state from before `step_frames`.
#[derive(Resource, Debug, Default)]
struct SavedGameTime {
    maximum_delta: Option<Duration>,
    relative_speed: Option<f32>,
    paused_before_stepping: Option<bool>,
}

fn saved_game_time(world: &mut World) -> Mut<'_, SavedGameTime> {
    world.get_resource_or_insert_with(SavedGameTime::default)
}

/// One change to the game clock, applied by a world command.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum TimeControlAction {
    /// Stop `Time<Virtual>`.
    Pause,
    /// Let `Time<Virtual>` run again.
    Resume,
    /// Set the relative speed of `Time<Virtual>`.
    SetSpeed(f32),
    /// Make every frame advance real time by exactly this many milliseconds.
    FixedStep {
        /// Milliseconds per frame.
        milliseconds: f64,
    },
    /// Return to automatic real-time updates, and give back the speed and maximum frame delta the
    /// game had before the driver first changed them, without changing the pause state.
    RealTime,
    /// Remember whether time is paused, then let it run, for the frames of a `step_frames`.
    BeginFrameStepping,
    /// Restore the pause state remembered by [`TimeControlAction::BeginFrameStepping`].
    EndFrameStepping,
}

/// Why a [`TimeControlAction`] could not be applied.
#[derive(Debug)]
#[non_exhaustive]
pub enum TimeControlError {
    /// A time resource is missing, so `TimePlugin` is not part of the app.
    MissingResource(&'static str),
    /// The speed is not a finite number above zero and at most 1000.
    InvalidSpeed(f32),
    /// The step cannot be represented as a duration.
    InvalidFixedStep(TryFromFloatSecsError),
    /// The step is longer than 10000 milliseconds.
    FixedStepTooLong(f64),
}

impl fmt::Display for TimeControlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingResource(name) => write!(formatter, "time control needs {name}"),
            Self::InvalidSpeed(factor) => {
                write!(
                    formatter,
                    "time speed {factor} is not a finite number above 0 and at most \
                     {MAXIMUM_SPEED_FACTOR}"
                )
            }
            Self::InvalidFixedStep(source) => write!(formatter, "invalid fixed step: {source}"),
            Self::FixedStepTooLong(milliseconds) => write!(
                formatter,
                "fixed step {milliseconds} milliseconds is above the maximum of \
                 {MAXIMUM_FIXED_STEP_MILLISECONDS}"
            ),
        }
    }
}

impl std::error::Error for TimeControlError {}

fn virtual_time(world: &mut World) -> Result<Mut<'_, Time<Virtual>>, TimeControlError> {
    world
        .get_resource_mut::<Time<Virtual>>()
        .ok_or(TimeControlError::MissingResource("Time<Virtual>"))
}

fn update_strategy(world: &mut World) -> Result<Mut<'_, TimeUpdateStrategy>, TimeControlError> {
    world
        .get_resource_mut::<TimeUpdateStrategy>()
        .ok_or(TimeControlError::MissingResource("TimeUpdateStrategy"))
}

/// Applies one clock change directly to the world.
///
/// # Errors
///
/// Returns [`TimeControlError`] when a time resource is missing or the value is unusable.
pub fn apply_time_action(
    world: &mut World,
    action: TimeControlAction,
) -> Result<(), TimeControlError> {
    match action {
        TimeControlAction::Pause => virtual_time(world)?.pause(),
        TimeControlAction::Resume => virtual_time(world)?.unpause(),
        TimeControlAction::SetSpeed(factor) => {
            if !factor.is_finite() || factor <= 0.0 || factor > MAXIMUM_SPEED_FACTOR {
                return Err(TimeControlError::InvalidSpeed(factor));
            }
            let game_speed = virtual_time(world)?.relative_speed();
            saved_game_time(world)
                .relative_speed
                .get_or_insert(game_speed);
            virtual_time(world)?.set_relative_speed(factor);
        }
        TimeControlAction::FixedStep { milliseconds } => set_fixed_step(world, milliseconds)?,
        TimeControlAction::RealTime => give_back_game_time(world)?,
        TimeControlAction::BeginFrameStepping => {
            let was_paused = virtual_time(world)?.is_paused();
            saved_game_time(world).paused_before_stepping = Some(was_paused);
            virtual_time(world)?.unpause();
        }
        TimeControlAction::EndFrameStepping => {
            let was_paused = saved_game_time(world).paused_before_stepping.take();
            match was_paused {
                Some(true) => virtual_time(world)?.pause(),
                Some(false) => virtual_time(world)?.unpause(),
                None => {}
            }
        }
    }
    Ok(())
}

fn set_fixed_step(world: &mut World, milliseconds: f64) -> Result<(), TimeControlError> {
    if milliseconds > MAXIMUM_FIXED_STEP_MILLISECONDS {
        return Err(TimeControlError::FixedStepTooLong(milliseconds));
    }
    let step = Duration::try_from_secs_f64(milliseconds / 1000.0)
        .map_err(TimeControlError::InvalidFixedStep)?;
    *update_strategy(world)? = TimeUpdateStrategy::ManualDuration(step);
    let game_maximum_delta = virtual_time(world)?.max_delta();
    saved_game_time(world)
        .maximum_delta
        .get_or_insert(game_maximum_delta);
    // Otherwise `Time<Virtual>` clamps the step and the game advances less than asked.
    let mut virtual_time = virtual_time(world)?;
    if step > virtual_time.max_delta() {
        virtual_time.set_max_delta(step);
    }
    Ok(())
}

fn give_back_game_time(world: &mut World) -> Result<(), TimeControlError> {
    *update_strategy(world)? = TimeUpdateStrategy::Automatic;
    let (speed, maximum_delta) = {
        let mut saved = saved_game_time(world);
        (saved.relative_speed.take(), saved.maximum_delta.take())
    };
    let mut virtual_time = virtual_time(world)?;
    if let Some(speed) = speed {
        virtual_time.set_relative_speed(speed);
    }
    if let Some(maximum_delta) = maximum_delta {
        virtual_time.set_max_delta(maximum_delta);
    }
    Ok(())
}

/// Queues a world command that applies `action`, recording any failure in [`DriverStatus`].
pub fn queue_time_action(commands: &mut Commands, action: TimeControlAction) {
    commands.queue(move |world: &mut World| {
        if let Err(problem) = apply_time_action(world, action) {
            note_operation_failure_in_world(
                world,
                FailedOperation::Time,
                "time",
                &problem.to_string(),
            );
        }
    });
}

/// Registers the system that reports the game clock in the status.
pub struct DriverTimeControlPlugin;

impl Plugin for DriverTimeControlPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SavedGameTime>()
            .add_systems(Last, report_time_state);
    }
}

fn report_time_state(
    virtual_time: Res<Time<Virtual>>,
    update_strategy: Res<TimeUpdateStrategy>,
    mut status: ResMut<DriverStatus>,
) {
    status.paused = virtual_time.is_paused();
    status.speed = virtual_time.relative_speed();
    status.fixed_step_milliseconds = match *update_strategy {
        TimeUpdateStrategy::ManualDuration(step) => Some(step.as_secs_f64() * 1000.0),
        _ => None,
    };
    status.virtual_elapsed_seconds = virtual_time.elapsed_secs_f64();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world_with_time() -> World {
        let mut world = World::new();
        world.init_resource::<Time<Virtual>>();
        world.init_resource::<TimeUpdateStrategy>();
        world
    }

    #[test]
    fn pause_speed_and_fixed_step_change_the_clock() {
        let mut world = world_with_time();
        apply_time_action(&mut world, TimeControlAction::Pause).expect("pause");
        apply_time_action(&mut world, TimeControlAction::SetSpeed(2.0)).expect("speed");
        let fixed_step = TimeControlAction::FixedStep { milliseconds: 20.0 };
        apply_time_action(&mut world, fixed_step).expect("fixed step");
        let virtual_time = world.resource::<Time<Virtual>>();
        assert!(virtual_time.is_paused());
        assert!((virtual_time.relative_speed() - 2.0).abs() < f32::EPSILON);
        assert!(matches!(
            world.resource::<TimeUpdateStrategy>(),
            TimeUpdateStrategy::ManualDuration(step) if *step == Duration::from_millis(20)
        ));
    }

    #[test]
    fn real_time_restores_speed_and_strategy_but_not_the_pause() {
        let mut world = world_with_time();
        apply_time_action(&mut world, TimeControlAction::Pause).expect("pause");
        apply_time_action(&mut world, TimeControlAction::SetSpeed(3.0)).expect("speed");
        let fixed_step = TimeControlAction::FixedStep { milliseconds: 5.0 };
        apply_time_action(&mut world, fixed_step).expect("fixed step");
        apply_time_action(&mut world, TimeControlAction::RealTime).expect("real time");
        let virtual_time = world.resource::<Time<Virtual>>();
        assert!(virtual_time.is_paused());
        assert!((virtual_time.relative_speed() - 1.0).abs() < f32::EPSILON);
        assert!(matches!(
            world.resource::<TimeUpdateStrategy>(),
            TimeUpdateStrategy::Automatic
        ));
    }

    #[test]
    fn large_fixed_step_raises_max_delta_and_real_time_restores_it() {
        let mut world = world_with_time();
        let fixed_step = TimeControlAction::FixedStep {
            milliseconds: 500.0,
        };
        apply_time_action(&mut world, fixed_step).expect("fixed step");
        let max_delta = world.resource::<Time<Virtual>>().max_delta();
        assert_eq!(max_delta, Duration::from_millis(500));
        apply_time_action(&mut world, TimeControlAction::RealTime).expect("real time");
        let max_delta = world.resource::<Time<Virtual>>().max_delta();
        assert_eq!(max_delta, Duration::from_millis(250));
    }

    #[test]
    fn real_time_restores_the_game_set_max_delta_and_speed() {
        let mut world = world_with_time();
        {
            let mut virtual_time = world.resource_mut::<Time<Virtual>>();
            virtual_time.set_max_delta(Duration::from_millis(100));
            virtual_time.set_relative_speed(0.5);
        }
        let fixed_step = TimeControlAction::FixedStep {
            milliseconds: 500.0,
        };
        apply_time_action(&mut world, fixed_step).expect("fixed step");
        apply_time_action(&mut world, TimeControlAction::SetSpeed(4.0)).expect("speed");
        apply_time_action(&mut world, TimeControlAction::SetSpeed(8.0)).expect("speed again");
        apply_time_action(&mut world, TimeControlAction::RealTime).expect("real time");
        let virtual_time = world.resource::<Time<Virtual>>();
        assert_eq!(virtual_time.max_delta(), Duration::from_millis(100));
        assert!((virtual_time.relative_speed() - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn real_time_leaves_settings_the_driver_never_changed() {
        let mut world = world_with_time();
        {
            let mut virtual_time = world.resource_mut::<Time<Virtual>>();
            virtual_time.set_max_delta(Duration::from_millis(100));
            virtual_time.set_relative_speed(0.5);
        }
        apply_time_action(&mut world, TimeControlAction::RealTime).expect("real time");
        let virtual_time = world.resource::<Time<Virtual>>();
        assert_eq!(virtual_time.max_delta(), Duration::from_millis(100));
        assert!((virtual_time.relative_speed() - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn speed_and_fixed_step_limits_are_inclusive() {
        let mut world = world_with_time();
        let speed = TimeControlAction::SetSpeed(MAXIMUM_SPEED_FACTOR);
        assert!(apply_time_action(&mut world, speed).is_ok());
        let too_fast = TimeControlAction::SetSpeed(1001.0);
        assert!(apply_time_action(&mut world, too_fast).is_err());
        let longest = TimeControlAction::FixedStep {
            milliseconds: MAXIMUM_FIXED_STEP_MILLISECONDS,
        };
        assert!(apply_time_action(&mut world, longest).is_ok());
        let too_long = TimeControlAction::FixedStep {
            milliseconds: 10_001.0,
        };
        assert!(apply_time_action(&mut world, too_long).is_err());
    }

    #[test]
    fn a_huge_speed_that_bypasses_validation_fails_the_command_without_panicking() {
        let mut world = world_with_time();
        world.init_resource::<DriverStatus>();
        queue_time_action(&mut world.commands(), TimeControlAction::SetSpeed(1e30));
        world.flush();
        assert_eq!(world.resource::<DriverStatus>().time_operations_failed, 1);
        let speed = world.resource::<Time<Virtual>>().relative_speed();
        assert!((speed - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn frame_stepping_restores_the_state_it_began_with() {
        let mut world = world_with_time();
        apply_time_action(&mut world, TimeControlAction::BeginFrameStepping).expect("begin");
        assert!(!world.resource::<Time<Virtual>>().is_paused());
        apply_time_action(&mut world, TimeControlAction::EndFrameStepping).expect("end");
        assert!(!world.resource::<Time<Virtual>>().is_paused());

        apply_time_action(&mut world, TimeControlAction::Pause).expect("pause");
        apply_time_action(&mut world, TimeControlAction::BeginFrameStepping).expect("begin");
        assert!(!world.resource::<Time<Virtual>>().is_paused());
        apply_time_action(&mut world, TimeControlAction::EndFrameStepping).expect("end");
        assert!(world.resource::<Time<Virtual>>().is_paused());
    }

    #[test]
    fn rejects_unusable_values_and_missing_resources() {
        let mut world = world_with_time();
        assert!(apply_time_action(&mut world, TimeControlAction::SetSpeed(0.0)).is_err());
        assert!(
            apply_time_action(
                &mut world,
                TimeControlAction::FixedStep {
                    milliseconds: f64::NAN
                }
            )
            .is_err()
        );
        let mut empty_world = World::new();
        assert!(apply_time_action(&mut empty_world, TimeControlAction::Pause).is_err());
    }

    #[test]
    fn a_queued_time_action_with_a_bad_value_counts_as_a_failure() {
        let mut world = world_with_time();
        world.init_resource::<DriverStatus>();
        queue_time_action(&mut world.commands(), TimeControlAction::SetSpeed(0.0));
        world.flush();
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.time_operations_failed, 1);
        assert_eq!(status.errors.len(), 1);
        assert_eq!(
            crate::checks::exit_for_failures(status),
            bevy::app::AppExit::error()
        );
    }
}
