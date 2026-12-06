//! The built-in `clipboard` check: the text on the game's clipboard.

use bevy::{clipboard::Clipboard, prelude::*};
use serde_json::Value;

use crate::{
    checks::register_built_in_check_in_world,
    clipboard_injection::{ClipboardAccess, ClipboardReadOutcome},
    discovery::DriverDescribe,
};

const CHECK_NAME: &str = "clipboard";

const NO_CLIPBOARD_MESSAGE: &str =
    "the game has no ClipboardPlugin, so the clipboard cannot be read";

/// Registers the `clipboard` check. A game check with the same name wins, whether the game
/// registers it before or after this plugin is added.
pub struct DriverClipboardCheckPlugin;

impl Plugin for DriverClipboardCheckPlugin {
    fn build(&self, app: &mut App) {
        register_built_in_check_in_world(
            app.world_mut(),
            CHECK_NAME,
            clipboard.described(
                "The clipboard's text, or null when it is empty or holds no text. No arguments",
            ),
        );
    }
}

// Bevy's in-game clipboard reads as "" before anything is copied, while the OS clipboard reports
// no content, so both mean null. That also lets a bare `wait_until clipboard` after
// `clipboard_set ""` wait for the copy in every game.
fn clipboard_value(outcome: ClipboardReadOutcome) -> Result<Value, String> {
    match outcome {
        ClipboardReadOutcome::Text(text) if text.is_empty() => Ok(Value::Null),
        ClipboardReadOutcome::Text(text) => Ok(Value::String(text)),
        ClipboardReadOutcome::NoText => Ok(Value::Null),
        ClipboardReadOutcome::NotReady => Err("the clipboard was not ready to be read".to_owned()),
        ClipboardReadOutcome::Failed(error) => {
            Err(format!("could not read the clipboard: {error}"))
        }
    }
}

// Bevy's `fetch_text` needs `&mut`, but a read is not a change, so it bypasses change detection.
// Otherwise a `wait_until clipboard` polling each frame would wake every game system that runs on
// `resource_changed::<Clipboard>`.
fn clipboard(clipboard: Option<ResMut<Clipboard>>) -> Result<Value> {
    let mut clipboard = clipboard.ok_or(NO_CLIPBOARD_MESSAGE)?;
    Ok(clipboard_value(
        clipboard.bypass_change_detection().read_text(),
    )?)
}

#[cfg(test)]
mod tests {
    use bevy::clipboard::ClipboardError;
    use serde_json::json;

    use super::*;
    use crate::{DriverAppExt, checks::run_check};

    fn run(world: &mut World, arguments: Value) -> Result<Value, String> {
        run_check(world, CHECK_NAME, arguments).map_err(|problem| problem.to_string())
    }

    #[test]
    fn text_is_returned_as_a_string() {
        assert_eq!(
            clipboard_value(ClipboardReadOutcome::Text("Ada".to_owned())),
            Ok(json!("Ada"))
        );
    }

    #[test]
    fn empty_text_and_no_text_are_both_null() {
        assert_eq!(
            clipboard_value(ClipboardReadOutcome::Text(String::new())),
            Ok(Value::Null)
        );
        assert_eq!(
            clipboard_value(ClipboardReadOutcome::NoText),
            Ok(Value::Null)
        );
    }

    #[test]
    fn a_read_that_is_not_ready_or_fails_is_an_error() {
        assert_eq!(
            clipboard_value(ClipboardReadOutcome::NotReady),
            Err("the clipboard was not ready to be read".to_owned())
        );
        assert_eq!(
            clipboard_value(ClipboardReadOutcome::Failed(
                ClipboardError::ClipboardOccupied
            )),
            Err(
                "could not read the clipboard: clipboard access is temporarily locked by another \
                 process or thread"
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_game_without_a_clipboard_gets_an_error() {
        let mut app = App::new();
        app.add_plugins(DriverClipboardCheckPlugin);
        assert_eq!(
            run(app.world_mut(), Value::Null),
            Err(NO_CLIPBOARD_MESSAGE.to_owned())
        );
    }

    // Bevy's default features leave out `system_clipboard`, so this reads the in-game buffer and
    // never the real OS clipboard.
    #[test]
    fn the_in_game_clipboard_reads_null_until_text_is_set() {
        let mut app = App::new();
        app.init_resource::<Clipboard>();
        app.add_plugins(DriverClipboardCheckPlugin);
        assert_eq!(run(app.world_mut(), Value::Null), Ok(Value::Null));
        app.world_mut()
            .resource_mut::<Clipboard>()
            .set_text("copied words")
            .expect("the in-game clipboard accepts text");
        assert_eq!(run(app.world_mut(), Value::Null), Ok(json!("copied words")));
    }

    #[derive(Resource, Default)]
    struct ClipboardChangeCount(usize);

    fn count_clipboard_changes(
        clipboard: Res<Clipboard>,
        mut change_count: ResMut<ClipboardChangeCount>,
    ) {
        if clipboard.is_changed() {
            change_count.0 += 1;
        }
    }

    #[test]
    fn reading_does_not_mark_the_clipboard_changed() {
        let mut app = App::new();
        app.init_resource::<Clipboard>()
            .init_resource::<ClipboardChangeCount>()
            .add_plugins(DriverClipboardCheckPlugin)
            .add_systems(Update, count_clipboard_changes);
        app.update();
        let changes_after_insert = app.world().resource::<ClipboardChangeCount>().0;
        run(app.world_mut(), Value::Null).expect("the in-game clipboard reads");
        app.update();
        assert_eq!(
            app.world().resource::<ClipboardChangeCount>().0,
            changes_after_insert
        );
    }

    #[test]
    fn arguments_are_refused() {
        let mut app = App::new();
        app.init_resource::<Clipboard>();
        app.add_plugins(DriverClipboardCheckPlugin);
        assert!(run(app.world_mut(), json!({"format": "text"})).is_err());
    }

    fn game_clipboard_check() -> Value {
        json!("from the game")
    }

    #[test]
    fn a_game_check_registered_before_the_plugin_wins() {
        let mut app = App::new();
        app.add_check(CHECK_NAME, game_clipboard_check);
        app.add_plugins(DriverClipboardCheckPlugin);
        assert_eq!(
            run(app.world_mut(), Value::Null),
            Ok(json!("from the game"))
        );
    }

    #[test]
    fn a_game_check_registered_after_the_plugin_wins() {
        let mut app = App::new();
        app.add_plugins(DriverClipboardCheckPlugin);
        app.add_check(CHECK_NAME, game_clipboard_check);
        assert_eq!(
            run(app.world_mut(), Value::Null),
            Ok(json!("from the game"))
        );
    }
}
