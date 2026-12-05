# Rust client

The crate `bevy_input_driver_client` starts a game and drives it from a Rust test. It talks to the game with JSON-RPC over HTTP on 127.0.0.1. It has no Bevy dependency. It needs only `serde`, `serde_json`, and `ureq` (without TLS).

## Adding it

Neither crate is on crates.io yet (`publish = false`). Use a git dependency, and pin it with `rev = "<commit>"` or `tag = "<tag>"` so your tests do not change when the repository does.

Use the client crate directly. Your code then says `use bevy_input_driver_client::...`:

```toml
[dev-dependencies]
bevy_input_driver_client = { git = "https://github.com/halfdeadgames/bevy_input_driver", rev = "<commit>" }
```

Or turn on the `client` feature of the main crate. Your code then says `use bevy_input_driver::client::...`, and the macro is `bevy_input_driver::assert_check!`.

```toml
[dev-dependencies]
bevy_input_driver = { git = "https://github.com/halfdeadgames/bevy_input_driver", rev = "<commit>", features = ["client"] }
```

The game itself must add `InputDriverPlugin` and register the checks and targets the test uses.

## Launching

`Launch` describes how to start the game. Every method takes `self` and returns it.

| Method | Meaning |
| --- | --- |
| `Launch::binary(path)` | The game's program. In an integration test, use `env!("CARGO_BIN_EXE_<name>")`. |
| `arg(value)`, `args(values)` | Extra arguments, after the driver's own flags. |
| `offscreen()`, `onscreen()` | `--drive-off-screen` (the default) or `--drive-on-screen`. |
| `seed(n)` | `--seed n`. |
| `fixed_time_step(duration)` | Sends `time_fixed_step` once the game is ready. |
| `port(n)` | The port to listen on. 0, the default, picks a free port. |
| `window_size(width, height)` | `--drive-window-size WxH`. The size is logical, and the game runs with scale factor 1, so screenshots are exactly that many pixels. Each side is from 1 to 8192. |
| `without_remote()` | `--drive-port off`. For script-only runs with `GameProcess`. `Driver::launch` refuses it at once, because a driver needs the port. |
| `startup_timeout(duration)` | How long to wait for the first drawn frame. Default 30 seconds. |
| `working_dir(path)` | The game's working folder. |
| `log_file(path)` | Where the game's output goes. Default: a file in the per-launch temp folder. |

`Driver::launch(launch)` starts the game and waits until `drive/status` shows the game's own process id, `render_ready` true, and at least one rendered frame. If the port was 0 and the game ends by itself while starting, it tries once more on a new port.

`Driver::connect(port)` attaches to a game that already runs. That driver does not own the game and never stops it on drop. `Driver::quit(self)` still sends `quit`.

## Sending commands

`driver.send(command)` queues one command and blocks until the game has finished it. It returns a `CommandOutput`.

| Command | Does |
| --- | --- |
| `WaitForFirstFrame` | Waits until the render pipelines compiled and a frame was drawn. |
| `Click(target)` | Moves to the target, presses and releases the left mouse button. |
| `Drag { from, to }` | Presses at `from`, moves to `to`, releases. |
| `TypeText(text)` | Types each character as a key press. |
| `PressKey(key)` | Taps the key: presses it, then releases it. |
| `HoldKey(key)` | Presses the key and keeps it down. |
| `ReleaseKey(key)` | Lets go of a key that `HoldKey` pressed. |
| `StepFrames(n)` | From a paused state, runs `n` frames and pauses again. |
| `Read(check)` | Reads a check. `driver.check(name)` is the easier way. |
| `ReadWith { check, arguments }` | Reads a check and gives it an input. `driver.check_with(name, arguments)` is the easier way. |
| `Screenshot { path, region }` | Saves a PNG. `driver.screenshot()` is the easier way. |
| `WaitUntil { check, timeout }` | Waits in the game until a check holds. `driver.wait_for` does this. |
| `TimeFixedStep(duration)` | Every frame advances time by exactly this much. |
| `Quit` | Asks the game to exit. `send` returns once the process has ended. |
| `Custom(method)` | Calls a method registered with `add_remote_method`, with no parameters. |
| `Command::line(text)` | Sends a `.drive` text line, such as `key_tap Escape`. |

`Command` is `#[non_exhaustive]`. `command.to_json()` shows the JSON the game receives.

The window commands are `WindowMinimize`, `WindowRestore`, `Focus(bool)`, and `Resize { width, height }` (whole logical pixels, 1 to 8192; use `Command::line` for a fractional size). `driver.screenshot()` returns a `Screenshot` whose `image_size()` is the saved file's `[width, height]` in pixels, read from the `image_size` of its `drive/status` record, or `None` when the game did not report it.

Before it sends anything, `send` checks the command and returns `DriverError::InvalidCommand` for a position, fraction, or comparison limit that is NaN or infinite, and for a `WaitUntil` timeout that is zero or above 3600 seconds, and for a `TimeFixedStep` above 10,000 milliseconds (the game's own limits). The builders never fail, so the error comes from `send`. The value builders `Check::equals`, `not_equals`, and `with_arguments`, `Target::with`, and the arguments of `check_with` take any `Serialize` value. They refuse a NaN or infinity at any depth, such as inside a `Vec` or a struct, and the error names the builder and the place, for example `equals is NaN at [2].speed`. `assert_check!` panics with the same words. Some mistakes are not caught: a NaN inside a `serde_json::Value` you build yourself (`json!` has already turned it into `null`), direct construction of a `Command` variant such as `ReadWith`, `Command::line`, and `Custom`.

### Targets

```rust
Target::named("New Game")                          // an entity by Name
Target::named("Volume Slider").at_fraction(0.25, 0.5)  // a point inside the node
Target::named("Player").camera("WorldCamera")      // a world entity, through one named camera
Target::text("Options")                            // visible text (the ui_text target)
Target::pixel(10.0, 20.0)                          // logical pixels
Target::kind("cell").with("column", 3).with("row", 5)  // a target the game registered
```

A pixel target works for `Click`, `Drag`, and as a one-pixel screenshot region.

### Keys

`Key` has one variant for every Bevy `KeyCode` that a bare name can spell, such as `Key::Enter`, `Key::KeyA`, `Key::NumpadAdd`, and `Key::F12`. Its names are the `KeyCode` names. `Key::ALL` lists them all. `KeyCode::Unidentified` is left out, because it carries a platform code.

### Checks

```rust
Check::new("state").equals("Playing")
Check::new("player_hp").greater_than(0)
Check::new("enemy_count").not_equals(0)
Check::new("timer").less_than(30.0)
Check::new("inventory").with_arguments(serde_json::json!({"slot": 1}))
```

With no comparison, a returned null or false fails and any other value passes. To accept null or false, use an equals comparison. Adding a second comparison replaces the first.

## Reading values

`driver.check("player_hp")` returns a `CheckValue`. Read it with `as_i64()`, `as_f64()`, `as_bool()`, `into_string()`, or `as_json()`. A wrong type gives `DriverError::WrongType`, which names the check and the value it holds.

`driver.check_with(name, arguments)` does the same for a check that takes input:

```rust
let points = driver.check_with("resource", json!({"type": "Score", "path": ".points"}))?;
```

`driver.screenshot()` saves a PNG in the per-launch temp folder and returns a `Screenshot` once the file exists. `shot.path()` is an absolute path.

`driver.status()` returns the `drive/status` JSON.

`assert_check!(driver, "state" == "Playing")` and `assert_check!(driver, "player_hp" != 0)` panic with the check name, the expected and actual values, and the path of the last screenshot.

## Shutting down

Dropping a `Driver` that started its game sends `quit` (2 second HTTP limit), waits up to 5 seconds, then kills the game. This happens even when the test panicked. The per-launch temp folder is removed, unless the thread is panicking, so the log and screenshots stay for you.

`driver.quit()` does the same and returns `Result<Option<GameExit>, DriverError>`. If the game did not exit within 5 seconds and had to be killed, it returns `DriverError::Timeout` instead, because a killed game has no real exit code.

While the game process lives, `send` keeps waiting for a slow game, up to the command's own time limit. A dead game gives `GameExited` at once.

## GameProcess

`GameProcess` starts the game without waiting for it to be ready. A test runner can use it to run a script and wait for the exit.

- `GameProcess::spawn(&launch)`
- `id()`, `port()`, `log_path()`, and `log_tail()` (the last 25 lines)
- `port()` returns `Option<u16>`: `None` for a launch made with `without_remote()`.
- `log_tail_lines(count)` returns the last `count` lines. It reads the last 64 KiB of the log, so a large count can return fewer lines.
- Both tails drop terminal color codes. The client also starts the game with `NO_COLOR=1`, so Bevy writes the log file itself without them.
- `wait_timeout(duration)` returns `Some(GameExit)` or `None` when the game still runs.
- `kill()`

Dropping a `GameProcess` kills a game that still runs.

### GameExit: telling a crash from a kill

`GameExit` says how the game ended:

- `code()` is the exit code, or `None` when a signal ended the game.
- `signal()` is the signal number. It is always `None` off Unix.
- `was_killed()` is true when this client ended the game with `kill()`.
- `success()` is true when the code is 0 and the client did not kill the game.

`was_killed()` exists because on Windows a kill and a crash both look like plain exit codes. Check it before you call an exit a crash. `GameExit` implements `Display`: `exited with code 101`, `was killed by the driver`, or `was ended by signal 9`.

```rust
match driver.send(Command::Click(Target::Named("Play".to_owned()))) {
    Err(DriverError::GameExited { exit, .. }) if exit.code() == Some(101) => { /* the game panicked */ }
    Err(DriverError::GameExited { exit, .. }) if exit.was_killed() => { /* the driver stopped it */ }
    other => { /* ... */ }
}
```

## Errors

`DriverError` is `#[non_exhaustive]` and implements `Display` and `std::error::Error`.

| Kind | When |
| --- | --- |
| `Launch { reason, log_tail }` | The game could not start, ended while starting, or was not ready in time. |
| `CommandFailed { index, command, reason }` | The game refused, failed, or skipped a command. |
| `GameExited { exit, log_tail }` | The game process ended while a command ran. `exit` is a `GameExit`. |
| `Timeout { what, after }` | Something took longer than the client allows. |
| `CheckTimedOut { check, condition, last_value, after, note }` | A `wait_for` or `Command::WaitUntil` did not see the check hold in time. The text reads `check "state" did not equal "Playing" within 5s; last value "Menu"`. `last_value` is read from the game's message, so a shortened message gives none and `note` holds the game's text. |
| `Connection { port, reason, attached }` | The game could not be reached. `attached` is true for a driver from `Driver::connect`, whose message then asks whether the game runs with `--drive-port`. |
| `Protocol { reason }` | The game's reply was not understood, or was larger than the client's 10 MiB limit. |
| `InvalidCommand { reason }` | The command holds a non-finite number or an unallowed `WaitUntil` timeout. Returned before anything is sent. |
| `WrongType { check, expected, actual }` | A check's value has another type than asked for. |

`index` counts the commands this driver sent, from 0, failed ones included. The launch's time step is not counted. A failed command does not stop the driver: you can send the next one.

The text of a failed command reads like this:

```text
command 9 (click "Nonexistent Button") failed: <the game's message>
```

## Running the tests

```text
cargo test -p bevy_input_driver_client
cargo test -p bevy_input_driver --features client --test client_commands
```

The first runs the client's unit tests. The second checks that every command the client can build parses with the game's own parser. One more test launches the demo and is ignored by default:

```text
cargo build --example driver_demo
DRIVE_DEMO_BIN=<path to driver_demo> cargo test -p bevy_input_driver_client --test demo -- --ignored
```

## A fixture game with a typed-client test

The folder `fixtures/menu_game` holds a small menu game and a test file that drives it with the typed client. The test launches the game off screen, so it needs a graphics adapter. A plain `cargo test --workspace` skips it. Run it with:

```text
cargo test -p menu_fixture --features drive --test menu
```
