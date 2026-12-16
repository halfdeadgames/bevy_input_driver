# bevy_input_driver

Lets an automated tester drive a running Bevy 0.20 game. It injects keyboard, mouse (including drags), scroll, touch, and gesture input, and takes screenshots. Commands arrive live over the Bevy Remote Protocol (BRP, HTTP JSON-RPC on 127.0.0.1) or from a JSON Lines file named at launch. The game cannot tell injected input from real input: each input is written as both its `bevy_input` message and the matching `WindowEvent`, the same way `bevy_winit` does, so `bevy_picking` and `bevy_ui` react normally. By default the real OS cursor never moves.

## Setup

In the game's `Cargo.toml`, make the driver an optional git dependency behind a feature:

```toml
[dependencies]
bevy_input_driver = { git = "https://github.com/halfdeadgames/bevy_input_driver", optional = true }

[features]
input_driver = ["dep:bevy_input_driver"]
```

In `main.rs`, add the plugin after `DefaultPlugins`:

```rust
#[cfg(feature = "input_driver")]
app.add_plugins(bevy_input_driver::InputDriverPlugin::default());
```

The plugin is idle by default: it adds no BRP server, no input blocking, and no driver systems except one change check on `DriverSeed` per frame, so a game launched without these flags runs as if the plugin were absent. Activate it with `--drive-script <path>` (run a script), `--drive-port <port>` (serve BRP for live driving; `--drive-port=<port>` also works), or the plugin fields `script_path` and `port`. The flags override the fields. An active driver serves BRP on the `--drive-port` port, or on the `port` field if no flag is given, or on 15702 if neither is set. The port must be from 1 to 65535 (0 asks the system for any free port, which no client could find), and the last `--drive-port` given wins. A bad `--drive-port` value is logged and recorded in `drive/status` under `errors`, and the driver falls back to the field or 15702. `--seed` alone does not activate the driver, and `DriverSeed`, `add_check`, `add_target`, `add_driver_state`, `add_save_hooks`, and `add_remote_method` work while idle. When idle, the driver logs one info line that says how to activate it.

To keep your own BRP settings (port, headers, extra transports), add `RemotePlugin` before the driver. The active driver then adds only its `drive/*` methods (and your `add_remote_method` methods) to it, keeps your HTTP port, and warns if `--drive-port` or the `port` field was also given:

```rust
app.add_plugins(RemotePlugin::default())          // the game's own BRP, first
   .add_plugins(InputDriverPlugin::default());    // driver reuses it when active
```

The order matters: if `RemotePlugin` is added after `InputDriverPlugin` while the driver is active, Bevy panics with its own "plugin already added" message.

`InputDriverPlugin` has `port` (default none, which means idle unless another activator is set), `script_path` (default none), `seed` (default none), and `update_window_cursor_position` (default false). By default the driver keeps its cursor only in `drive/status` and does not write `Window::cursor_position`, so `window.cursor_position()` stays empty; `bevy_picking` and `bevy_ui` are unaffected. Set the field to true if your game reads `window.cursor_position()`. Warning: `bevy_winit` compares each changed window with a private cache, so with the field on, any later change to the `Window` (a title or cursor icon, for example) warps your real OS cursor to the injected position. Turn it on only for unattended runs. Without your own `RemotePlugin` added first, the active driver adds one, with the built-in `world.*` methods still available.

`InputDriverPlugin` also has `allow_failed_pipelines` (default false). By default a screenshot taken while any shader pipeline has failed to compile still saves its image, but counts in `screenshots_failed`, because the image may be blank. Set the field to true for a game with known, harmless pipeline failures. It does not change `wait_until_drawn`'s own check.

Try it with the demo scene: `cargo run --example driver_demo -- --drive-port 15702`, then `python tools/drive.py status` in another terminal. Without a flag the demo runs idle.

## Commands

One JSON object per command, tagged by `command`. Positions are logical pixels in the primary window, origin top left. Keys use Bevy `KeyCode` names, buttons use `MouseButton` names (`Left` by default). `mouse_move`, `click`, `touch`, `drag`, and `touch_drag` can also name a place your game defines instead of giving pixels; see [Targets](#targets).

| Command | Example |
| --- | --- |
| `key_down` | `{"command":"key_down","key":"KeyA","text":"a"}` |
| `key_up` | `{"command":"key_up","key":"KeyA"}` |
| `key_tap` | `{"command":"key_tap","key":"Space","hold_frames":2}` (default 1) |
| `type_text` | `{"command":"type_text","text":"hello"}` |
| `mouse_move` | `{"command":"mouse_move","x":100,"y":80}` or `{"command":"mouse_move","at":{"target":"cell","column":3,"row":5}}` |
| `mouse_down` / `mouse_up` | `{"command":"mouse_down","button":"Right"}` |
| `click` | `{"command":"click","x":140,"y":80}` (moves first when `x` and `y` or `at` are given) |
| `drag` | `{"command":"drag","from":[450,300],"to":[200,300],"frames":10}` (`from` and `to` can each be a target object; or give `"by":[200,0]` instead of `to` to end at `from` plus that offset, in logical pixels; negative values are allowed) |
| `scroll` | `{"command":"scroll","y":-3,"unit":"line"}` (`line` or `pixel`) |
| `touch` | `{"command":"touch","phase":"started","x":50,"y":60,"id":0}` (`started`, `moved`, `ended`, `canceled`; starting a finger that is already held fails) |
| `touch_drag` | `{"command":"touch_drag","from":[0,0],"to":[100,100],"id":0,"frames":10}` (takes `by` instead of `to`, like `drag`; without `id` it uses finger 0, or the lowest free finger if 0 is already held as the drag starts running; the result value is `{"id": N}`, the finger used) |
| `same_frame` | `{"command":"same_frame","steps":[{"command":"mouse_move","x":400,"y":300},{"command":"mouse_up"}]}` (sends its steps in one frame, so the game sees a move and a release in the same update; only `mouse_move`, `mouse_down`, `mouse_up`, `touch`, `key_down`, `key_up`, and `scroll` are allowed inside, and waits, drags, `click`, `key_tap`, and a nested `same_frame` are refused; at least one step; each step takes targets like it does alone, and every target resolves before any step is sent; `.jsonl` and `drive/send` only, not `.drive` text scripts) |
| `pinch` / `rotate` | `{"command":"pinch","delta":0.5}` |
| `pan` | `{"command":"pan","x":10,"y":0}` |
| `double_tap` | `{"command":"double_tap"}` |
| `gamepad_connect` / `gamepad_disconnect` | `{"command":"gamepad_connect","gamepad":0}` (a fake gamepad in slot 0 to 255; see [Gamepads](#gamepads)) |
| `gamepad_button` | `{"command":"gamepad_button","gamepad":0,"button":"south","value":1.0}` (value from 0.0 to 1.0, where 1.0 is pressed) |
| `gamepad_axis` | `{"command":"gamepad_axis","gamepad":0,"axis":"left_stick_x","value":-0.5}` (value from -1.0 to 1.0) |
| `focus` | `{"command":"focus","focused":true}` (sends the focus messages only; `Window::focused` and the real focus stay unchanged) |
| `file_hover` / `file_drop` | `{"command":"file_drop","path":"assets/level.txt"}` (the path is passed on unchanged and need not exist, but must not be empty) |
| `file_hover_cancel` | `{"command":"file_hover_cancel"}` |
| `ime_enable` / `ime_disable` | `{"command":"ime_enable"}` |
| `ime_preedit` | `{"command":"ime_preedit","text":"に","cursor":[0,3]}` (`cursor` is optional byte offsets, start to end, on character boundaries; leave it out to hide the cursor) |
| `ime_commit` | `{"command":"ime_commit","text":"日本"}` |
| `clipboard_set` / `clipboard_restore` | `{"command":"clipboard_set","text":"hello"}` (changes your real clipboard; see [Clipboard](#clipboard)) |
| `wait_frames` | `{"command":"wait_frames","frames":30}` |
| `wait_seconds` | `{"command":"wait_seconds","seconds":0.5}` (`seconds` from 0 to 3600; wall-clock time from `std::time::Instant`, so pausing or `time_fixed_step` does not change it) |
| `wait_until_drawn` | `{"command":"wait_until_drawn","timeout_seconds":60,"settle_frames":3}` (waits until the shaders in use have compiled; see below; timeout default 60, above 0 and at most 3600; `settle_frames` default 3, from 1 to 600) |
| `wait_until` | `{"command":"wait_until","check":"GameState","equals":"Playing","timeout_seconds":5}` (runs a registered check once per frame until it passes; same `arguments` and comparison keys as `expect`; `timeout_seconds` default 10, above 0 and at most 3600; see [wait_until](#wait_until)) |
| `screenshot` | `{"command":"screenshot","path":"shots/start.png"}`; add `"region"` to keep only part of the window: `[x, y, width, height]` in logical pixels, or a UI node by `Name` such as `"region":"Inventory Panel"`, and `"padding"` (logical pixels, 0 or more, default 0) to grow it on every side. The region is clipped to the window, and `drive/status` lists it in `screenshots_saved` as `{"path", "image_size", "region", "clipped"}` (latest 50; the list holds every saved screenshot, cropped or not). In that record `region` is an array `[x, y, width, height]`, while the command's own result value uses an object `{x, y, width, height}`. The node is looked up when the command runs, not when the capture completes, and only the window edge clips (parent clipping and scroll containers are ignored). A region fully outside the window, a name that is not a UI node, a window resized after the request, or a minimized window records an error and writes no file. |
| `window_minimize` / `window_restore` | `{"command":"window_minimize"}` (see [Minimized windows](#minimized-windows)) |
| `resize` | `{"command":"resize","width":800,"height":600}` (really resizes the primary window, in logical pixels; each side above 0 and at most 8192, and at most 8192 physical pixels after the window's scale factor) |
| `real_input` | `{"command":"real_input","blocked":false}` (`blocked` is required; see [Blocking real input](#blocking-real-input)) |
| `release_all` | `{"command":"release_all"}` |
| `quit` | `{"command":"quit"}` (exit code 1 if any command failed, otherwise 0; a launch script also quits by itself when it ends, see [Exit codes](#exit-codes)) |
| `expect` | `{"command":"expect","check":"score","arguments":{"player":1},"equals":5}` (runs your registered check; `arguments` and the comparison are optional, and `not_equals`, `contains`, `less_than`, `at_most`, `greater_than`, `at_least`, and `within` can replace or extend `equals`; see [Checks](#checks); `hovered_entities` is built in) |
| `log` | `{"command":"log","text":"player ended at {player_position}"}` (writes a note with each `{check}` replaced by that check's value; see [Log notes](#log-notes)) |
| `read` | `{"command":"read","check":"resource","arguments":{"type":"Score","path":".points"}}` (runs a check once and records its value in the `value` of its `results` entry, without passing or failing; takes `check` and `arguments` like `expect`, but no comparison; an unknown check name counts in `reads_failed`; text form: `read GameState`) |
| `set_seed` | `{"command":"set_seed","seed":42}` (sets `DriverSeed`) |
| `time_pause` / `time_resume` | `{"command":"time_pause"}` (pauses or resumes `Time<Virtual>`) |
| `time_speed` | `{"command":"time_speed","factor":0.5}` (factor must be finite, above 0, and at most 1000) |
| `time_fixed_step` | `{"command":"time_fixed_step","milliseconds":16.667}` (every frame advances exactly that many milliseconds; the value must be above 0 and at most 10000) |
| `time_real` | `{"command":"time_real"}` (automatic real-time updates; restores the speed and max delta the game had before the driver first changed them; does not unpause) |
| `step_frames` | `{"command":"step_frames","frames":5}` (resume, run exactly 5 frames, then restore the earlier pause state; at least 1) |
| `save_state` / `load_state` | `{"command":"save_state","path":"saves/slot1.txt"}` (runs your registered hook) |
| `remote` | `{"command":"remote","method":"world.mutate_resources","params":{"resource":"my_game::Score","path":".points","value":7}}` (calls a BRP method inside the game; `params` is optional; see [Remote calls](#remote-calls)) |

### wait_until

`wait_until` stops guessing times: it runs a check each frame and continues the script once the check passes.

- The check can be any registered check: one from `add_check`, the `GameState` check that `add_driver_state` registers, or a built-in resource or component check. For example `{"command":"wait_until","check":"GameState","equals":"Playing","timeout_seconds":5}` (text form: `wait_until GameState == Playing timeout_seconds=5s`), or `{"command":"wait_until","check":"resource","arguments":{"type":"Volume","path":".0"},"at_least":0.5}`.
- A bare `wait_until <check>` with no comparison keeps waiting while the check returns null or false, and ends on any other Ok value. To wait for null or false, use a comparison such as `== false`.
- `timeout_seconds` is wall-clock time, so pausing game time does not stretch it.
- An unknown check name fails at once. Any other error (the check returned an error, an `entity_named` marker did not resolve, Bevy could not run it) keeps retrying until the timeout, because it can still come true.
- A timeout records one failed check naming the last value or error, stops the run like any failure (or continues, after `on_failure continue`), and `quit` exits with code 1.
- The default is 10 seconds, while `wait_until_drawn` defaults to 60: shader compiles can take long, but game logic should not.

Frame counts (`hold_frames`, `frames`, and `wait_frames`) are capped at 100000 per command; larger values are rejected. The driver writes injected input in `First`, after Bevy swaps its message buffers and before `bevy_picking` reads window events. So picking, `bevy_input`, and `bevy_ui` react to it in the same frame as they would to a real device, and pointer commands (`click`, `drag`, `touch`, `touch_drag`, and `scroll`) no longer add an extra frame at the end. `drive/clear` also cancels touches the driver started, and pauses time again if a `step_frames` was running. Each command it drops gets a result with the outcome `skipped` and the message `dropped by drive/clear`. So does the command that was running, unless it had already failed. These results are not counted in `commands_skipped`, which counts only commands dropped after a failure.

### drive/wait

`drive/wait` answers once, when your commands have finished. You do not need to poll `drive/status`. Params, both optional:

- `ids`: command ids from `drive/send`, such as `[3, 4]`. Each must be a positive whole number. Without `ids`, it waits for the driver to be idle, the same as `idle` in `drive/status`.
- `timeout_seconds`: a positive number, default 30. It counts real time from when the request first reaches the game.

Reply:

```json
{"done": true, "results": [], "pending": [], "missing": []}
```

- `results`: the `drive/status` results of the asked ids, in id order. It is empty without `ids`. A finished `screenshot` has a `value` of `{"path": "shots/a.png", "region": {"x": 0, "y": 0, "width": 320, "height": 120}, "clipped": false}`: `path` as given, `region` in logical window pixels after padding and clipping (`null` for a full-window screenshot), and `clipped` true when the region was cut to fit the window. It is worked out when the command runs, before the file is written, from the window size of the last frame, so a resize earlier in the same frame is not reflected.
- `pending`: asked ids still queued or running when the time ran out.
- `missing`: asked ids that are not queued, not running, and not in the kept results, as `{"id": 4, "reason": "..."}`. The reason is either `no command with this id was sent yet` or `its result is no longer kept (drive/status keeps the latest 200)`. A missing id does not block the wait.
- `done` is `false` when the time ran out. That is a normal reply, not an error. A bad param is an error that names the problem.

Call it as `drive/wait`, not `drive/wait+watch`, because the `+watch` form would keep streaming replies. Two clients that wait at the same time with identical params share one start time. `tools/drive.py send --wait` and `send-file --wait` use `drive/wait` with the sent ids. For finished `save_state` and `load_state` commands, they print `ok saved <path>` or `ok loaded <path>`.

Every command is visible to game systems for at least one frame of its own. The one exception is `same_frame`: the steps of one group share a single frame, so a step is not visible alone. A press and a release of the same button or key in one group are invisible to `pressed()` too; only systems that read `just_pressed`, `just_released`, or the raw input messages see them. If a step fails while it is applied (for example a touch that starts a finger already held) or its target does not resolve, the error reads `same_frame step N: ...` and the later steps of the group are not sent. A target that does not resolve stops the group before any step is sent, but a step that fails while it is applied leaves the earlier steps of the group applied: a button or finger they pressed stays held until a later command releases it. `key_tap` is down, wait `hold_frames`, up, wait one frame, because a press and release in one frame are invisible to `pressed()`. `drag` moves to `from`, presses, makes `frames` evenly spaced moves ending exactly at `to`, or at `from` plus `by`, and releases.

## Live use over BRP

BRP methods: `drive/send` (one command object or an array; all are parsed before any is queued; it replies `{"queued":N,"queue_length":M,"ids":[...]}` with the ids of the new commands in order), `drive/status`, and `drive/clear` (empties the queue and releases everything the driver holds, including a file hover, IME state, and injected focus; during a launch script it keeps the script's `quit`, so the run still ends, and if the clear dropped any command from a script line, the game exits with code 1 and `errors` holds a line naming `drive/clear`). `drive/status` reports `frame_count`, `queue_length`, `idle`, `waiting` (the wait that holds the queue, or null; see [Reading the active wait](#reading-the-active-wait)), `cursor_position`, `held_keys`, `held_buttons`, `held_touches`, `hovered_file` (the file the driver hovers over the window, or null), `ime_enabled` (true after `ime_enable` until `ime_disable` or a release), `injected_focus` (the focus the driver last injected with `focus` and has not released yet, or null; a release writes a focus message only when the window's real focus differs, and `Window::focused` itself is never changed), `pending_screenshots`, `screenshots_saved` (the latest 50 saved screenshots, oldest first, each `{"path","image_size","region","clipped"}`; `image_size` is the saved file's `[width, height]` in pixels, and `region` is null for a full-window shot, else an array `[x, y, width, height]`, unlike the object `{x, y, width, height}` in the command's result value), `screenshots_saved_count` (every screenshot saved since launch), `errors` (last 50), and `script_loaded`, `seed`, `paused`, `speed`, `fixed_step_milliseconds` (null under real time), `virtual_elapsed_seconds`, `state_operations` (last 50 entries such as `saved saves/slot1.txt`), `checks` (last 50 check results), `notes` (the latest 50 notes from `log` commands, oldest first, each `{"id","source","line","text"}`; see [Log notes](#log-notes)), `checks_failed` (every failed check since launch), `targets_failed` (every failed target since launch; see [Targets](#targets)), `remote_calls_failed` (every failed `remote` command since launch; see [Remote calls](#remote-calls)), `drawn_waits_failed` (every `wait_until_drawn` that timed out since launch), `logs_failed` (every `log` command that named an unknown check since launch), `reads_failed` (every `read` command that named an unknown check since launch), `screenshots_failed` (every requested screenshot that ended without a file since launch), `inputs_failed` (every input command that was not delivered since launch, such as one sent with no primary window), `clipboard_operations_failed` (every `clipboard_set` or `clipboard_restore` that failed since launch), `window_operations_failed` (every `resize`, `window_minimize`, or `window_restore` that failed since launch), `time_operations_failed` (every time command that failed since launch), `script_clears_failed` (every `drive/clear` that dropped launch script commands since launch), `results` (the latest 200 commands, oldest first, each `{"id","source","line","text","outcome","message"}`, plus `value` for a `read`, a `screenshot`, or a `remote` with a non-null reply, with `outcome` `ok`, `failed`, or `skipped`; see [Stopping on the first failure](#stopping-on-the-first-failure)), `commands_skipped` (commands dropped after a failure since launch), `render_ready`, `pipelines_pending`, `failed_pipelines` (each entry has `label`, `shader_paths`, and `error`), `render_frame_count` (runs of Bevy's `Render` schedule, or null without a renderer), `window_size` (the primary window's `[width, height]` in physical pixels, or null without a primary window), `window_minimized`, `window_os_minimized` (see [Minimized windows](#minimized-windows)), `window_os_focused` (see [Blocking real input](#blocking-real-input)), `real_input_blocked` (see [Blocking real input](#blocking-real-input)), and `pid` (the game's process id; it is 0 until the first frame has run; the launcher uses it to find the game again, see [Launcher](#launcher)). The time, render, and window fields are refreshed once per frame, and `speed` reads 0 until the first frame finishes. `render_frame_count` usually runs 1 or 2 behind `frame_count`, because a frame is drawn while the next one runs. It counts render runs, not frames shown on screen, so it keeps rising in a minimized window.

The helper `tools/drive.py` needs only Python 3 (see [Python tools: requirements](#python-tools-requirements)):

```text
python tools/drive.py send '{"command":"click","x":140,"y":80}' --wait
python tools/drive.py send '[{"command":"key_tap","key":"KeyA"},{"command":"screenshot","path":"shots/a.png"}]' --wait
python tools/drive.py send-file tests/smoke.jsonl --wait --timeout 60
python tools/drive.py run tests/drive/buy_sword.drive --timeout 30s
python tools/drive.py status
python tools/drive.py wait --timeout 30
python tools/drive.py clear
```

`drive.py status` prints short text. `drive.py status --json` prints the raw `drive/status` JSON. The text shows the frame, window, time, seed, queue, and render readiness. It also shows the current value of each registered state, the failure counters above 0 (including `commands_skipped`), and the latest errors. Counters at 0 are left out:

```text
frame       212
window      1280x720 minimized=false
time        paused=false speed=1.0 fixed_step=none
seed        7
queue       idle (0 queued)
ready       yes
states      GameState=MainMenu
failures    none
```

A `waiting` line appears while a wait holds the queue. Lines for failed render pipelines, blocked real input, and screenshots appear only when they have something to report. The `states` line is left out when `drive/list` cannot be read.

Start the game with `--drive-port <port>` first, such as `cargo run --example driver_demo -- --drive-port 15702`; a plainly launched game is idle and answers nothing. Use `--port N` before the action for a non-default port.

The exit codes are the same for every action:

- 0: everything passed.
- 1: something ran and failed. A command failed or was skipped, an id is missing, or a wait timed out.
- 2: nothing could run. The usage was wrong, the game is not reachable, the game answered with an error (for example a syntax error in a script), or a launch failed.

Ctrl-C ends the helper with exit code 130, the shell convention for an interrupt.

If the game stops answering while `send --wait` or `send-file --wait` is waiting, after it had accepted the commands (for example after a `quit` command), the game has exited. The helper then reads the game's exit code through the session file, the same way `run` does (Windows only). Code 0 prints `ok the game exited with code 0` and exits 0. Any other code prints `FAIL the game exited with code N` and exits 1. When no code can be read, it prints `FAIL the game exited before its results were read` and exits 1. With `--json` it prints the wait object with `"ended": "game_exited"` and `"exit_code"` (null when unreadable).

#### Errors under --json

With `--json`, every exit path prints exactly one JSON object on standard output, and the plain-text diagnostic stays on standard error. A failure that is not a result is `{"ok": false, "error": "<code>", "message": "..."}`. The codes are:

- `unreachable`: the game does not answer on the port (exit 2).
- `error_reply`: the game answered with an error (exit 2; `details` holds the error object).
- `bad_reply`: the answer was not JSON, was not a JSON-RPC object, or was an HTTP error status such as 500 (exit 2).
- `timeout`: the game accepted the connection but did not reply in time (exit 1).
- `stale_session`: the session file names a game that is gone, or a pid that now runs another program (exit 2). When the error comes from `quit` or `launch --replace`, the object also has `pid`, `program` (null when it could not be read), and `game`.
- `bad_input`: a JSON argument could not be read (exit 2).
- `bad_file`: a script file is missing, is a folder, is not valid UTF-8, or has a bad `.jsonl` line under `send-file` (exit 2).
- `no_commands`: `run` was given a file with no commands (exit 2).
- `script_rejected`: the game, or a bad `.jsonl` line under `run`, rejected the script, with its `line` (exit 2).
- `queue_mismatch`: `run` sent N commands and the game queued a different number (exit 2).
- `no_game`: `quit` found no game to quit (exit 2).
- `interrupted`: Ctrl-C (exit 130).
- `already_running`, `build_failed`, `port_in_use`, `not_ready`, and `session_failed`: launch failures (exit 2).

Every `--timeout` takes a plain number of seconds or a duration: `500ms`, `30s`, `2m`, or `1.5s`, and at most one day (`1440m`). A value that is neither, or a duration longer than one day, is a usage error that names the value (exit 2).

#### Output of send and send-file

`send` without `--wait` prints `ok queued N` (N is the number of commands). With `--json`, it prints the `drive/send` reply as one JSON object.

`send --wait` and `send-file --wait` print one line for each finished command, in order: `ok <text>`, `FAIL <text>: <message>`, or `skip <text>`. A `read` is one line with its value (`ok read x = 5`), and a finished `save_state` or `load_state` is `ok saved <path>` or `ok loaded <path>`. With `--json`, they print exactly one object and nothing else on standard output:

```json
{"ok": true, "ids": [1, 2], "done": true, "ended": "finished", "exit_code": null, "results": [], "pending": [], "missing": []}
```

Problems that are not results (a missing id, a timeout) go to standard error.

#### Running a script file

`python tools/drive.py run tests/drive/buy_sword.drive [--timeout 30s] [--json]` sends a whole `.drive` or `.jsonl` file in one `drive/send`, waits for every command, and gives one verdict. A syntax error queues nothing. It prints one line for each command with its file line, then the verdict:

```text
line 7 ok click "Buy"
line 8 FAIL expect player_gold == 90: expected 90, got 100
line 9 skip screenshot shots/shop.png
FAIL buy_sword.drive line 8: expected 90, got 100
```

A pass ends with `PASS buy_sword.drive (9 of 9 commands, 0.6 s)` and exit 0. A fail exits 1 and names the first failed line. If the game rejects the script, nothing ran: it prints `<file> line L: <message> (nothing was run)` and exits 2. If the wait times out, it exits 1 and names the lines still pending. A file with no commands, or a game that queues a different number of commands than the file holds, is not a pass: `run` says so and exits 2.

With `--json`, `run` prints one object: `ok`, `script` (the file name), `commands`, `passed`, `failed`, `skipped`, `unread` (commands that have no result in the reply), `elapsed_ms`, `failures` (a list of `{"line", "text", "message"}`), `results` (each `drive/wait` result plus its file `line`), `ended` (`finished`, `timed_out`, or `game_exited`), `pending_lines`, `exit_code`, and `verdict`. `exit_code` is null unless `ended` is `game_exited` and the game's exit code could be read. `verdict` is the game's final verdict line without its `[drive] ` prefix, such as `PASS menu_flow.drive`. It is null unless the exit code could not be read and the game's log held a verdict line. A rejected script prints `{"ok": false, "error": "script_rejected", "line": L, "message": "..."}`.

If the script ends with `quit`, the game may exit before its results are read. When a session file names the game, `run` reads the game's exit code (Windows only): code 0 is a pass, any other code is a fail that names the code. When the code cannot be read (on Linux and macOS it never can), `run` and `send --wait` use the game's own final verdict line instead. They look for the last `[drive] PASS` or `[drive] FAIL` line in the session's game log. This works only when `drive.py launch` started the game and the session's process id matched the `pid` in the game's `drive/status` when the command was sent. `PASS` exits 0 and `FAIL` exits 1. The message says it is the driver's verdict, not the process exit code, and quotes the line. With `--json`, `send --wait` prints the same `verdict` key. If there is no verdict line (the game crashed, or the conditions above do not hold), `run` exits 1 and says `the game exited before its results were read; end scripts sent with run without quit`. It also says how many commands had no result read. Those commands count as neither passed nor failed.

### Asking the game what it offers

`drive/list` tells you what the game registered, so you do not have to read its source. It takes no params, or `{"only": "checks"}`, `"targets"`, `"states"`, `"named_entities"`, `"commands"`, or `"methods"` to get one section. Any other key or value is an error that names the allowed ones. The reply holds these keys:

- `checks` and `targets`: one entry per name, sorted, as `{"name","source","takes_arguments","takes","description"}`. `source` is `built_in`, `game`, or `state`. A game check that replaces a built-in shows `game`. `takes_arguments` is true when the system takes an `In` input; rely on it. `takes` is only a hint: the short type name of the `In<T>` input (`Value` for `In<Value>`), or null. Its text may change, and it cuts generic arguments, so `In<Vec<Cell>>` shows `Vec`. The built-in checks and targets (`resource`, `component`, `exists`, `hovered_entities`, `clipboard`, and `name`) report `takes` null with `takes_arguments` true where they take arguments; their description lists the arguments. `description` is null unless the game gave one.
- `states`: one entry per `add_driver_state` type, as `{"name","current","values"}`. `current` is the `Debug` text of the state (the same text the state check returns), or null while it does not exist. `values` lists the variant names, so a data variant shows as `Level(3)` in `current` but as `Level` in `values`. `values` is null unless the state type has `#[derive(Reflect)]` and is registered in Bevy's type registry.
- `named_entities`: every entity with a `Name`, disabled ones included, as `{"name","entity","parent","disabled","components","components_omitted"}`, sorted by name. `components` lists the short type names of the entity's components, without `Name`: the game's own components first, then Bevy's (types from a `bevy_` or `bevy::` path), alphabetical within each group, at most 8. Every entry is a real type name. `components_omitted` is how many more there were, 0 when none. A component whose name cannot be found is left out and not counted. It holds at most 500 entries; `named_entities_omitted` counts the rest. `named_entities_omitted` always sits next to `named_entities`, even when you ask for `only` `named_entities`.
- `commands`: one entry per script command, in table order, as `{"name","fields","example"}`. `fields` lists `{"name","required","positional"}`; a positional field may be written without its name, in order. `example` is one `.drive` line that parses into that command. An agent that never saw the game can learn every command from this section.
- `methods`: the game's own BRP methods from `add_remote_method`, sorted by name, as `{"name","description"}`. `description` is null unless the game gave one. The `drive/*` methods and Bevy's own methods are not listed.
- `save_hooks`: true when the game called `add_save_hooks`, so `save_state` and `load_state` work. It sits next to the sections and is present even when you ask for `only` one section.

Every key above is present in the full reply, and holds null when there is no value. With `only`, the reply holds just that section plus `save_hooks`, and `named_entities_omitted` next to `named_entities`. The sections and the `source` values may grow later, so a client should ignore keys and values it does not know.

A game adds a description with `.described`:

```rust
use bevy_input_driver::{DriverAppExt, DriverDescribe};

app.add_check("score", score.described("Player score"))
    .add_target("cell", cell.described("Center of a board cell (column, row)"))
    .add_check("player_health", player_health); // no description is fine

app.add_remote_method("game/score", score_method.described("Returns the current score"))
    .add_remote_method("game/reset", reset_method); // no description is fine
```

The helper prints the lists as tables: `python tools/drive.py list`, `python tools/drive.py list checks`, `python tools/drive.py list commands`, `python tools/drive.py list methods`, or `python tools/drive.py list entities --json` for the raw reply (`entities` and `named_entities` both work; with a section word, `--json` prints only that section). In the TAKES column the helper shows the `takes` hint, or `yes` when only `takes_arguments` is true. The entities table has a COMPONENTS column.

When a name is wrong, the error tells you the right ones:

- `drive/send` rejects the whole batch when a command names a check that is not registered, with the usual invalid-params error: `command 1: no check named "scor"; did you mean "score"? (python tools/drive.py list checks lists them)`. Target and entity names are still checked when the command runs.
- A missing entity name lists the names that exist, sorted, at most 10, each cut to its first 40 characters plus `...`: `no entity named "Player" (named entities now: MainCamera, PlayButton, Title)`. More than 10 end with `and N more`.
- Clicking visible UI text that is not there lists the UI texts shown now: `no entity named "Buy" and no UI text "Buy" (UI texts now: "Back", "Buy Item", "Iron Sword")`.

## Launcher

`tools/drive.py launch` builds the game, starts it off screen, and waits until it has drawn its first frame. After that, every `drive.py` call finds the game without `--port`, and `drive.py quit` stops it.

```text
python tools/drive.py launch --example driver_demo --seed 7
ok launched pid=8812 port=51234 seed=7 ready_after=2.4s session=.drive/session.json
python tools/drive.py send "click \"New Game\"" --wait
python tools/drive.py quit
ok quit exit_code=0
```

### launch

`launch [--bin NAME | --example NAME | --game PATH] [--features F] [--release] [--seed N] [--port N] [--on-screen] [--timeout DURATION] [--replace] [--json] [-- extra game arguments]`

- With `--bin`, `--example`, or neither (the package's default binary), it runs `cargo build` and takes the executable from cargo's report. With `--game`, it starts that file and does not build.
- It starts the executable itself, not `cargo run`, so the process id is the game's. The game runs in the current folder, detached, with its output in `.drive/game.log`.
- The game gets `--drive-port`, `--seed` when you give one, `--drive-off-screen` unless you pass `--on-screen`, and then your extra arguments.
- Without `--port`, it asks the OS for a free port. If the game runs but its port stays closed for 15 seconds, or the port opens but does not answer `drive/status` with the game's pid within 15 seconds, it kills the game and tries once more with a new port.
- Ready means `drive/status` answers with the game's own `pid`, `render_ready` is true, and `render_frame_count` is at least 1. `--timeout` (default 60 seconds) limits the wait.
- If the build fails, the game exits early, or the wait times out, it kills the game, removes the session file, and exits 2 with a plain message. An early exit shows the exit code and the last 20 lines of the log. Every launch failure exits 2.
- If a session file exists and its game is still alive, `launch` refuses and names the pid and port. `--replace` quits that game first. A stale session file is removed with a one-line note.
- With `--port N`, `launch` first checks that nothing answers on that port, and refuses before it builds or starts anything. If a game with the driver answers, the message names its pid: `port 15702 is already used by pid 9120 (a game with the driver); run drive.py quit --port 15702 first, or pick another port`. Otherwise it says `port 15702 is already in use by another program; pick another port`.
- `--json` prints one JSON object: the session fields below, plus `ok` (true), `ready_after` (seconds), `elapsed_ms` (the whole launch, including the build), and `session` (the file's path). A failure prints one object on standard output instead, `{"ok": false, "error": "<code>", "message": "..."}`, and the plain text still goes to standard error. The codes are `already_running`, `build_failed`, `port_in_use`, and `not_ready` (the game exited early, never became ready, or never opened its port). For example, on one line:

```json
{"version": 1, "pid": 8812, "port": 51234, "seed": 7, "exe": "C:\\work\\game\\target\\debug\\examples\\driver_demo.exe", "args": ["--drive-port", "51234", "--seed", "7", "--drive-off-screen"], "log": "C:\\work\\game\\.drive\\game.log", "started_at": "2026-12-02T10:15:00Z", "cwd": "C:\\work\\game", "ok": true, "ready_after": 2.4, "elapsed_ms": 9300, "session": ".drive/session.json"}
```

`--on-screen` only leaves out `--drive-off-screen`. It does not add `--drive-on-screen`.

### The session file

`.drive/session.json` is written only after the game is ready. Other clients may read it too.

```json
{
  "version": 1,
  "pid": 8812,
  "port": 51234,
  "seed": 7,
  "exe": "C:\\work\\game\\target\\debug\\examples\\driver_demo.exe",
  "args": ["--drive-port", "51234", "--seed", "7", "--drive-off-screen"],
  "log": "C:\\work\\game\\.drive\\game.log",
  "started_at": "2026-12-02T10:15:00Z",
  "cwd": "C:\\work\\game"
}
```

`exe`, `log`, and `cwd` are absolute paths in the OS's own form (backslashes on Windows, which JSON escapes as `\\`). `seed` is null when none was given. `started_at` is ISO 8601 in UTC. A client that sees a `version` it does not know should not use the file.

#### Finding the session from any folder

By default the file is `./.drive/session.json`, so `drive.py` must run in the folder where the game was launched. To work from another folder, name the file. The first rule that applies wins:

1. `--port N` (the session is ignored).
2. `--session PATH`, a global option that goes before the action, as in `python tools/drive.py --session /work/game/.drive/session.json run tests/buy.drive`.
3. The environment variable `DRIVE_SESSION`, with the same kind of path.
4. `./.drive/session.json`.
5. The port 15702.

`launch` writes the session file at the chosen path and the game log as `game.log` in the same folder. `quit`, `run`, `send`, and the other actions read the file from there. When nothing answers, the message names the file that was looked at.

When `--port` is not given, every `drive.py` action reads the file. It checks that the process is alive and that `drive/status` answers with the same `pid`. If not, it removes the file and stops with `the game from .drive/session.json (pid N) is gone` or `port P now answers with pid M, not pid N`, followed by `; run drive.py launch again`. A process that is alive but does not answer is reported and the file stays. An explicit `--port` ignores the session. A leftover `.drive/session.json` in the current folder takes precedence over the default port 15702, and it is removed with a message when it is stale. With no session file and no `--port`, the port is 15702; if nothing answers there, the message adds `no .drive/session.json in <folder>; run drive.py launch here, or pass --port`.

### quit

`quit [--timeout DURATION] [--json]` reads `drive/status`, sends the `quit` command, waits for the process to end (default 10 seconds), kills it after that, and deletes the session file.

- On Windows it reads the real exit code: `ok quit exit_code=0`. The `ok` prefix appears only when the code is 0; otherwise it prints `quit exit_code=1 (the game reported a failure)`.
- Elsewhere it cannot read the exit code. It reports the verdict from the last status instead (1 when any `*_failed` counter is above 0, else 0): `ok quit verdict=0 (exit code not readable on this OS)`, or `quit verdict=1 (exit code not readable on this OS; the driver's verdict)`.
- With `--json`, the object has `pid`, `exit_code`, `verdict`, `killed`, `ok` (true when the result is 0), and `elapsed_ms`.
- If it had to kill the game, it prints `killed pid=N after 10s` and exits 1.
- When `drive/status` does not confirm the session's pid, `quit` (and `launch --replace`) first checks that the pid still runs the game path in the session file, because the OS may have given the pid to another program. If the pid runs another program, or its program cannot be read, nothing is stopped. The command removes the session file and exits 2 with `not stopped: pid 4120 is running C:/Program Files/Editor/editor.exe, not the game from .drive/session.json (C:/game/target/debug/my_game.exe); the session is stale and was removed`.
- Its exit code is 0 when the game exited with code 0. It is 1 when the game exited with any other code, was killed, or (when the code cannot be read) the driver's verdict was 1. The real code is in the message and in `--json` as `exit_code`. A test runner can use `drive.py quit` as the pass or fail result.
- When there is no game to quit, it exits 2. If the session file names a pid that has already exited, it says so, with the exit code when it can be read and the last line of the game log: `no game is running: pid 18244 (from .drive/session.json) has exited with code 101. Last log line: thread 'main' panicked at src/shop.rs:57 ...`. It removes the stale session file.
- With `--port` and no session, it sends `quit` and reports only that it was sent. If nothing answers on that port, it exits 2. With `--json` it prints `{"ok": true, "sent": true, "port": N, "tracked": false, "elapsed_ms": M}`.

### Exit codes

| Command | Code | Meaning |
| --- | --- | --- |
| `launch` | 0 | The game is ready. |
| `launch` | 2 | The build failed, the game exited early, the wait timed out, the port is in use, or a live game is already in the session. |
| `quit` | 0 | The game exited with code 0. |
| `quit` | 1 | The game exited with another code, or had to be killed. |
| `quit` | 2 | There is no game to quit. |
| `run`, `send --wait`, `send-file --wait`, `wait` | 0 | Everything passed. |
| `run`, `send --wait`, `send-file --wait`, `wait` | 1 | A command failed or was skipped, an id is missing, or the wait timed out. |
| any | 2 | Nothing could run: bad usage, the game is not reachable, a stale session was found, the game answered with an error, or a launch failed. |
| any | 130 | Interrupted with Ctrl-C (the shell convention for an interrupt). |

The game's own exit codes (see [Exit codes](#exit-codes) of the launch file) are shown in the message and in `--json` as `exit_code`. `quit` and `run` turn every code other than 0 into 1.

A game repo should add `.drive/` to its `.gitignore`.

## Python tools: requirements

- Python 3.10 or newer (tested on 3.15). On Windows, use `py -3` when `python` opens the Microsoft Store.
- There is nothing to install with pip for `drive.py` and the checker scripts. They use only the standard library.

The tools in `tools/`:

- `drive.py`: drives a running game from a shell (send, run, wait, launch, quit, list).
- `run_demo_scripts.py`: runs every script in `scripts/` through the demo and checks its exit code. A script that should exit 1 must also print a `[drive] FAIL` verdict line other than "script not run". Any text on the `# expected output:` lines near the top of a script (`// expected output:` in a .jsonl) must appear in the game's output.
- `check_format_examples.py`: checks that the examples in `docs/script-format.md` match `tests/data/script_format_examples.tsv`.
- `check_failure_counters.py`: checks that every kind of failure has its own `*_failed` counter.
- `command_table.py`: prints a markdown outline of every script command from `src/commands.rs`.
- `test_drive.py`: unit tests for `drive.py` that need no game. Run `python -I -m unittest discover -s tools -p "test_*.py"`.
- `drive_client.py`: a Python client that lets pytest and other test harnesses drive the game (see "Python client (pytest)").
- `test_drive_client.py` and `test_drive_status.py`: unit tests for `drive_client.py` and for the `status` text that `drive.py` prints. The `unittest` command in the line above runs them too.

`drive_client.py` also uses only the standard library. Its sample tests in `tools/pytest_example/` are the one exception: they need pytest 8 or newer. To install it, run `pip install pytest`. See "Python client (pytest)" below for how to use the client.

## Python client (pytest)

`tools/drive_client.py` lets a Python test launch the game off screen, send `.drive` lines, wait for each one to finish, and check values. A failed command raises `DriveError` (an `AssertionError`), and the message names the command text.

```python
from drive_client import Game, DriveError

with Game.launch(example="menu_flow", seed=42) as game:
    game.send('click "New Game"', 'type_text "Ayla"', "key_tap Enter")
    assert game.read("GameState") == "Playing"
```

- `Game.launch(exe=, example=, bin=, features=, release=, seed=, on_screen=, timeout=, log_path=, extra=)`: starts the game and waits for its first drawn frame. Give exactly one of `exe`, `example`, or `bin`. It builds with cargo for `example` and `bin`.
  Without `log_path` the log goes to a new temp folder. `close()` deletes that folder when the game exited with code 0, and keeps it after any other outcome (a nonzero code, a kill, or an error in the `with` block) so you can read the log. A folder you pass with `log_path` is never deleted.
- `Game.connect(port)`: attaches to a game that is already running.
- `game.send(*lines, timeout=30.0)`: sends `.drive` lines or command dicts, waits for them, and returns the results. It raises `DriveError` when one failed, was skipped, is missing, or timed out.
- `game.read(check)`: returns a check's value as plain JSON.
- `game.rpc(method, params=None)`: calls any `drive/*` method and returns its result.
- `game.status()` and `game.list(section=None)`: return `drive/status` and `drive/list`.
- `game.close()`: sends quit, kills the game if it does not exit, and returns the exit code. The `with` block calls it for you.
- `game.port`, `game.pid`, and `game.log_path`: where the game listens, its process id, and its log file.

`drive_client.py` needs `drive.py` in the same folder. Copy both files, or add `tools/` to `sys.path`. It uses only the standard library. See "Python tools: requirements" for the Python version.

The sample tests in `tools/pytest_example/` show a `game` fixture and three tests for `examples/menu_flow.rs`. They need `pip install pytest` (pytest 8 or newer). Run them from the crate folder with `python -m pytest tools/pytest_example`. The first run builds the example with cargo.

## Rust client

The crate `bevy_input_driver_client` lets a Rust test launch the game and drive it with typed commands. It has no Bevy dependency. See [docs/client.md](docs/client.md) for the full guide.

Neither crate is on crates.io yet. Use a git dependency, and pin it with `rev = "<commit>"` or `tag = "<tag>"`. Add it in one of two ways:

```toml
[dev-dependencies]
# Your code says `use bevy_input_driver_client::...`:
bevy_input_driver_client = { git = "https://github.com/halfdeadgames/bevy_input_driver", rev = "<commit>" }
# Or, through the main crate, so your code says `use bevy_input_driver::client::...`:
bevy_input_driver = { git = "https://github.com/halfdeadgames/bevy_input_driver", rev = "<commit>", features = ["client"] }
```

Pick one. The example below uses the second form.

```rust
use std::time::Duration;
use bevy_input_driver::client::{Check, Command, Driver, DriverError, Key, Launch, Target};

#[test]
fn new_game_reaches_playing_state() -> Result<(), DriverError> {
    let mut driver = Driver::launch(
        // Use `.onscreen()` instead of `.offscreen()` to watch the run.
        Launch::binary(env!("CARGO_BIN_EXE_my_roguelike")).offscreen().seed(42),
    )?;
    driver.send(Command::WaitForFirstFrame)?;
    driver.send(Command::Click(Target::named("New Game")))?;
    driver.send(Command::TypeText("Ayla".to_owned()))?;
    driver.send(Command::PressKey(Key::Enter))?;
    driver.wait_for(Check::new("state").equals("Playing"), Duration::from_secs(5))?;
    bevy_input_driver::assert_check!(driver, "state" == "Playing");
    Ok(())
}
```

`send` returns when the game has finished the command. A failed command gives an error that names the command number, the command, and the game's message.

Dropping the `Driver` always shuts the game down, even when the test panicked. It sends `quit`, waits up to 5 seconds, then kills the game. The driver picks a free port and a temp folder for you. The folder is removed on drop, except when the test panicked, so the game's log stays for you to read.

## Running a folder of scripts (drive-suite)

`drive-suite` runs every `.drive` script in a folder against your game, one at a time. It compares each screenshot with a baseline image and prints one result line per script. One command is enough for a CI job:

```text
cargo build --release --features drive
drive-suite tests/drive --game target/release/my_game --out tests/drive/out --junit tests/drive/out/junit.xml
```

It exits with 0 when every script passed, 1 when at least one failed, and 2 when the suite could not run. Create the baselines once with `--update-baselines`. Install it with `cargo install --path suite`. Every flag, the `suite.toml` file, the output files, and a GitHub Actions example are in [docs/suite.md](docs/suite.md).

## Launch file

A JSON Lines file with one command per line. Blank lines and lines starting with `//` or `#` are skipped. The whole file is parsed first. If the file can't be read, a line is not a valid command, or `--drive-script` has no path after it, nothing is queued. The problem, with the file name and line number where they apply, is logged and recorded in `drive/status` under `errors`, and the game exits with code 2. A mistyped path ends the run instead of leaving the game idle. Code 2 tells a test runner the script never ran. Code 1 means it ran and a command failed.

```text
cargo run -- --drive-script tests/smoke.jsonl
```

`--drive-script` overrides `InputDriverPlugin::script_path`. The older spellings `--input-script` and `--on-screen` still work.

### Report and screenshot flags

Two more flags help a test runner that reads only exit codes and files:

```text
my_game --drive-script tests/inventory.drive --seed 42 --drive-off-screen \
        --drive-screenshot-dir tests/out/inventory \
        --drive-report tests/out/inventory/report.json
```

- `--drive-screenshot-dir <dir>` (or `--drive-screenshot-dir=<dir>`) saves every screenshot with a relative path under `<dir>` and creates any missing folders. An absolute path is not changed. The `path` in the command's result stays the path as given. Screenshots requested over BRP use the flag too.
- `--drive-report <file>` (or `--drive-report=<file>`) writes a JSON report when the run ends: after a `quit` (exit code 0 or 1), when the script could not run (exit code 2), and when the game exited early (exit code 3). A panic writes nothing. If the report cannot be written, the driver prints the reason to stderr and the exit code stays the same.
- `--drive-window-size <width>x<height>` (or `--drive-window-size=<width>x<height>`) creates the window at that logical size and sets its scale factor to 1, so screenshots are exactly that many pixels on every machine. Each side must be from 1 to 8192, like the `resize` command. A bad value stops the run at startup, as described below, and the window keeps its own size. It needs an active driver (a script or a port); an idle driver ignores it with a warning.
- `--drive-port off` (or `--drive-port=off`) runs without the remote-control port. A run with a script still works and writes its report. With no script, the driver stays idle.

A flag with no value (for example `--drive-report` as the last argument, or `--drive-report=`) stops the run at startup like a bad `--drive-script` does. An argument that starts with `--` right after the flag also counts as no value, so `--drive-report --seed 42` stops at startup. The driver prints a message that names the flag, records it in `drive/status` under `errors`, and exits with code 2 before any command runs. If `--drive-report` has a valid value, the `not_run` report is still written. This applies to an active driver, with or without a script. The report fields are described in the "Run report" section of [docs/script-format.md](docs/script-format.md).

### Exit codes

A launch script run ends with one of these codes:

| Code | Meaning |
| --- | --- |
| 0 | Every command ran and none failed. |
| 1 | A command failed (a check, a target, a `remote` call, a `wait_until_drawn`, a `log`, or a `read`). |
| 2 | The script could not be used, so nothing ran. |
| 3 | The game exited before the script finished. |
| 101 | The game panicked. This is Rust's own code; the driver does not change it. |

- The end of a script quits, exactly like a `quit` line, so `quit` is optional. A script that already ends with `quit` gets no second one.
- Code 2 covers a missing file, a bad line, and a check or target name that nothing is registered under. Every unknown name is reported with the script path and line, and a close match is suggested, such as `script t.drive line 8: unknown check "button_is_gren"; did you mean "button_is_green"?`. This is checked before any command runs.
- Entity names (`click "New Game"`) are not checked up front, because the entities do not exist yet. A name that matches nothing fails at run time, so the exit code is 1. The same goes for names sent live over `drive/send`, and for `remote` method names.
- Code 3 means the game wrote its own exit, or its last window closed, before the script reached its `quit`. The driver records an error that names the script line still running, or else the next line that had not started, such as `the game exited before the script finished; next line: t.drive:7`. If the game exited with its own error code (1 or higher), that code is kept, so code 3 only appears when the game's own exit was a success.
- Try `cargo run --example driver_demo -- --drive-script scripts/demo_no_quit.drive` (exits 0), `scripts/demo_unknown_name_fail.drive` (exits 2), and `scripts/demo_game_exits_fail.drive` (exits 3). Pressing Escape quits the demo. `tools/run_demo_scripts.py` reads a line such as `# expected exit code: 2` in a script's header.

### Console output

The driver prints plain lines to stdout, each starting with `[drive]`, so a test runner can read the console as well as the exit code:

```
[drive] menu_flow.drive: 9 commands
[drive]  1 ok    wait_until_drawn (0.8s)
[drive]  2 ok    click "New Game"
[drive]  3 ok    read hero_name = "Aria"
[drive]  6 FAIL  wait_until state == "Playing"
[drive]          timed out after 5s; last value "NameEntry"
[drive]  7 skip  expect hero_name == "Aria"
[drive] FAIL menu_flow.drive (line 15)
```

- A header names the script file and counts its commands, not counting the `quit` the driver adds at the end. A `quit` prints no result line, because the game exits before that command finishes; the verdict line takes its place.
- Every other command result gets one line: `ok`, `FAIL`, or `skip` (dropped after an earlier failure). Commands sent over `drive/send` print too.
- Wait commands (`wait_seconds`, `wait_frames`, `wait_until`, `wait_until_drawn`) show how long they took, in real seconds.
- A `read` line ends with ` = ` and the value as compact JSON, or ` = error: <problem>` when the check returned an error. A value over 100 characters is cut and ends in `...`; `drive/status` keeps the full value.
- A `FAIL` line is followed by one line with the failure message. A `skip` line has none.
- Every run ends with a verdict that agrees with the exit code. `PASS <file>` means exit 0. `FAIL <file> (line N)` names the first failed line that came from the script, not from `drive/send`; the `(line N)` part is left out when no script line failed.
- Code 2 prints each problem on its own line, then `FAIL <file>: script not run`. When the game exits early, the run prints `FAIL <file>: the game exited before the script finished (line N)`; the exit code is 3, or the game's own error code if it set one.
- Without a script, a `quit` prints `PASS` or `FAIL` alone.

### Stopping on the first failure

A failure is a failed `expect`, a `wait_until` that timed out, a target that could not be resolved, a failed `remote` call, or a `wait_until_drawn` that timed out. The first failure stops the run: the driver drops every queued command that is not marked `always`, releases everything it holds (including a file hover, IME state, and injected focus), and runs the `always` commands in order. A launch script then exits with code 1 by itself, even though its `quit` line was skipped. Over BRP, the rest of the queue is dropped the same way, but the game does not quit unless a launch script is still queued: if the stop drops or keeps any command from a launch script, the game quits by itself, even when the failing command came from `drive/send`. Every `quit` first waits until no screenshot is pending, for at most 5 seconds (then it records an error naming the pending paths and exits anyway), so a `quit` right after a `screenshot` needs no `wait_frames` before it.

Every failure message in `errors` starts with where the command came from: `scripts/menu.drive:14: expect player_hp >= 3: expected at least 3, got 2` for a script line (the path as given on the command line, then the line number and the original text), and `command 7: expect player_hp >= 3: ...` for a command sent over `drive/send`. Each dropped command gets a `skipped` entry in `results`, with the message `skipped after the failure at scripts/menu.drive:14`.

Mark a command that must run even after a failure, such as a final screenshot, with `always`: a word before the command in a `.drive` file (`always screenshot out/after.png`), or `"always": true` in a JSON command (`{"command":"screenshot","path":"out/after.png","always":true}`). `on_failure continue` (JSON `{"command":"on_failure","action":"continue"}`) keeps every command running after a failure, so one run reports every failure and `quit` still exits with code 1; `on_failure stop` switches back. `on_failure continue_expects` sits between the two: a failed `expect` or `read` is recorded and the run goes on, but any other failed command stops the run like `stop`. See `scripts/demo_continue_expects.drive` (exits 0) and `scripts/demo_continue_expects_fail.drive` (exits 1). See `scripts/demo_stop.drive` (exits 0) and `scripts/demo_stop_fail.drive` (exits 1).

A script with `expect` lines is a self-checking test: the process exits with code 1 if any check failed, so a test runner only needs the exit code. A final `quit` is optional, because the end of a script quits (see [Exit codes](#exit-codes)). Try `cargo run --example driver_demo -- --drive-script scripts/demo_checks.jsonl` (exits 0) and `scripts/demo_checks_fail.jsonl` (exits 1).

## Text scripts (`.drive`)

A launch file whose name ends in `.drive` uses a plain text format instead of JSON. Each line is one command, written with less punctuation and with `#` comments. The command words are the JSON command names, the main values come next in a fixed order, and optional fields are `name=value` with the JSON field name.

```text
# tests/menu.drive
wait_until_drawn timeout_seconds=30s
click "New Game"                     # an entity by its Name
click cell(column=3, row=5)          # a target your game registered
key_tap Space hold_frames=3
drag [10, 20] [200, 20] frames=30
wait_seconds 250ms
expect player_hp >= 3
expect player_pos within 0.5 of [14, 3.25]
quit
```

The file is parsed completely before anything runs. A bad line, or a check or target name that nothing is registered under, stops the run with exit code 2 and a message such as `script tests/menu.drive line 3 column 1: unknown command "key_tapp"; did you mean "key_tap"?`. `drive/send` also takes `.drive` lines as JSON strings, and `tools/drive.py send 'key_tap Space'` or `send-file tests/menu.drive` use that. Try `cargo run --example driver_demo -- --drive-script scripts/demo_text.drive` (exits 0) and `scripts/demo_text_fail.drive` (exits 1). The full format is in `docs/script-format.md`.

## Blocking real input

A real mouse resting over a newly shown window sends cursor positions that mix with injected ones, so the driver blocks real input while it is in control.

- Blocking starts when a launch script loads, or when the first live command arrives through `drive/send`. It lasts until the game exits or `{"command":"real_input","blocked":false}` turns it off. `{"command":"real_input","blocked":true}` turns it back on. After you send `real_input`, later live commands do not change the setting. `drive/status` reports the state as `real_input_blocked`, and one info line is logged each time it changes.
- Mouse: while blocked, the primary window's `CursorOptions::hit_test` is false, so on Windows the real pointer passes through the window to whatever is below. The driver writes it only when the blocked state changes, and never writes `Window::cursor_position`. In two tests on Windows 11, real mouse moves and scroll wheel turns over a blocked, unfocused window did not reach the game. winit supports `hit_test` on Windows, macOS, and Linux desktops, but not on the web, Android, or iOS. On those platforms, real pointer input can reach a blocked window while it is unfocused, because real keyboard and pointer messages are dropped only while the window has focus.
- Keyboard and pointer messages: real keys only reach a window that has keyboard focus, and the off-screen start leaves the window unfocused. So while blocked, the driver drops real input that arrives between frames. It does this only in frames where winit says the operating system window has focus, and only for the typed `KeyboardInput`, `MouseButtonInput`, `MouseWheel`, `CursorMoved`, `MouseMotion`, `TouchInput`, and gesture messages. Bevy's `Window::focused` field is not used for this, so an injected `focus` command cannot change in which frames input is dropped. `Ime` and `FileDragAndDrop` don't depend on keyboard focus, so their real messages are dropped in every blocked frame. The driver injects its own messages in `First`, and they keep Bevy's normal two-frame life, so a `FixedUpdate` system still sees them. Real `KeyboardFocusLost` is kept. Apps without a winit window, such as tests, drop real messages in every blocked frame. `window_os_focused` in `drive/status` shows winit's focus answer for the primary window: `true`, `false`, or `null` when there is no winit window. Read it to see whether real messages are being dropped. The driver reads it at the start of each frame, in `First`, so a focus change can show up one frame late.
- Gamepads: Bevy reads real gamepads whether or not the window has focus. While blocked, the driver hides every real gamepad by taking away its `Gamepad` component, so the game sees only the driver's fake gamepads. Turning blocking off gives the components back and releases any button or stick the gamepad last reported as held. A gamepad that disconnects while hidden stays gone. Limit: real connect and disconnect messages (`GamepadConnectionEvent`) still reach the game while blocked, and hiding and restoring removes and adds `Gamepad`, which triggers `Added<Gamepad>` and component observers.
- Window events: the same rules cover the input inside `Messages<WindowEvent>`. Its keyboard, mouse, touch, and gesture variants are dropped in frames where winit says the window has focus. Its `Ime` and `FileDragAndDrop` variants are dropped in every blocked frame. Every other variant still reaches the game, because those variants describe the window itself. That includes resizes, close requests, focus changes, `CursorEntered`, and `CursorLeft`.
- Known limits: while blocked, if a game system writes one of the typed messages listed above after `Last`, that message is lost. The same goes for the input variants of `WindowEvent`. This happens because the driver sets those queues aside right after `Last`.

## Gamepads

`gamepad_connect` creates a fake gamepad entity named `Input driver gamepad 0` (for slot 0), marked with `DriverGamepad`. Bevy adds its `Gamepad` component through commands, so the command ends the frame, and buttons and axes work from the next command on. Button names are Bevy's `GamepadButton` names in snake_case: `south`, `east`, `north`, `west`, `c`, `z`, `left_trigger`, `left_trigger2`, `right_trigger`, `right_trigger2`, `select`, `start`, `mode`, `left_thumb`, `right_thumb`, `d_pad_up`, `d_pad_down`, `d_pad_left`, and `d_pad_right`. Axis names are `left_stick_x`, `left_stick_y`, `left_z`, `right_stick_x`, `right_stick_y`, and `right_z`. Bevy's `GamepadSettings` filters still apply, so a stick value inside the dead zone (0.05 by default) reads as 0. `release_all` sets every held button and axis back to 0. `gamepad_disconnect` keeps the entity, and a later `gamepad_connect` on the same slot reuses it. If the game has despawned that entity, `gamepad_connect` spawns a new one, and button or axis commands report an error until you connect again. Like a real controller, a fake gamepad sends no release messages when it disconnects. Bevy removes its `Gamepad` component, so held buttons stop reading as pressed. A DualShock 4 turned off while a button was held showed the same thing.

## Clipboard

`clipboard_set` writes the game's `Clipboard` resource. That resource comes from Bevy's `ClipboardPlugin`, which is part of `DefaultPlugins`. With Bevy's `system_clipboard` feature (not on by default), that is your real operating system clipboard. The first `clipboard_set` in a run saves your clipboard text, and `clipboard_restore` or a normal exit puts it back. If you copy something yourself during the run, the restore leaves your new copy alone. If the driver can't read your clipboard first, it doesn't change it and reports an error. If a restore can't read or write the clipboard, for example because another app has it locked, the driver keeps your saved text so a later `clipboard_restore` can try again. Know these limits before you use it:

- During the run, your own copy and paste see the test text.
- Content that is not text, such as an image, can't be saved, so it is lost.
- If the game panics, the driver puts your text back as it crashes. The same rule applies: it does this only if your clipboard still holds the driver's text.
- If the game sets its own panic hook after the first `clipboard_set`, that hook replaces the driver's, and the crash restore does not run.
- If the game is killed (Task Manager, a test runner's timeout kill, or an abort), nothing can run. The test text stays on your clipboard.
- Without `system_clipboard`, Bevy keeps a clipboard inside the game, and your real clipboard is not touched.

To read the clipboard, use the built-in [`clipboard` check](#built-in-check-clipboard).

## Off-screen start

When a script path is given (`--drive-script` or `InputDriverPlugin::script_path`) and the process arguments do not contain `--drive-on-screen`, the driver places the primary window at (-30000, -30000), far off every monitor, and sets `Window::focused` to false so it does not steal focus. This happens before the operating system window exists, so it never flashes on screen. The window is not minimized, because a minimized window has no surface and screenshots are skipped. Set `InputDriverPlugin::off_screen_for_scripts` to false (default true) to turn this off in code. The setting is also stored in `DriverSettings`.

The flag `--drive-off-screen` gives the same off-screen start to a live run, one with no script, such as a game you drive over BRP. `tools/drive.py launch` adds `--drive-off-screen` for you.

An unfocused window runs under Bevy's default `WinitSettings::game()` unfocused mode: reactive low power, at most 60 frames per second. For performance tests, run on-screen and focused: pass `--drive-on-screen`, or run without a script. An on-screen window asks for focus as usual, but Windows may keep focus on the current window when a background program, such as an agent's shell, starts the game. Check `window_os_focused` in `drive/status`. If it reads `false`, click the window. Real clicks pass through the window while real input is blocked, so send `{"command":"real_input","blocked":false}` before you click.

## Reading the active wait

While a `wait_until`, `wait_seconds`, `wait_until_drawn`, `wait_frames`, or a `quit` that waits for screenshots holds the queue, `drive/status` reports it under `waiting`, so a client polling it can tell a long wait from a stuck one. It is null when nothing waits. Fields that do not apply are left out. The fields are `command`, `text` (the command as written, when known), `check` and `wanted` (`wait_until` only), `seconds_left` (time to the deadline, never below 0), and `frames_left` (`wait_frames` only). For `wait_until`, `last_value` holds the latest value that did not satisfy the comparison, or `last_error` holds the error when the check failed instead. For example, `{"command":"wait_until","text":"wait_until GameState == Playing timeout_seconds=5s","check":"GameState","wanted":"GameState == Playing","seconds_left":3.2,"last_value":"NameEntry"}`.

## Waiting for the first drawn frame

Bevy compiles shaders on background threads and skips drawing anything whose render pipeline is not ready, so the first frames of a run can be blank. Start a script with `wait_until_drawn` instead of a fixed `wait_frames`:

```text
{"command":"wait_until_drawn"}
{"command":"screenshot","path":"shots/start.png"}
```

The driver watches Bevy's `PipelineCache` in the render world. The game counts as drawn once 3 render frames in a row (or `settle_frames`, if the command gives it) had at least one pipeline, none queued or compiling, and no new ones. Only render frames after the command starts count (at least one more than that number, because the render world runs a frame behind), so a scene loaded or spawned just before the command is waited for too. The command then waits one more frame so that frame has been presented. `drive/status` shows the same check, always with 3 frames, as `render_ready`, with `pipelines_pending` counting the pipelines still compiling.

- On a timeout, an error such as `wait_until_drawn: timed out: 2 of 14 pipelines still compiling` is recorded (with the script line or command id in front; see [Stopping on the first failure](#stopping-on-the-first-failure)), 1 is added to `drawn_waits_failed`, and, like any failure, it stops the run unless `on_failure continue` is in effect. Other timeout reasons are that no pipelines exist (nothing is being drawn) or that the pipeline count kept changing.
- The command also fails, and adds 1 to `drawn_waits_failed`, in two more cases: at once when the app has no renderer (`wait_until_drawn: the app has no renderer, so nothing is drawn`), and when the wait ends with a pipeline that failed to compile.
- A game that keeps making new pipelines (materials or variants that change over time) may never have 3 quiet frames in a row, so the wait runs until the timeout. Pass a lower `settle_frames`, such as `{"command":"wait_until_drawn","settle_frames":1}`, to end on the first quiet frame. Fewer frames give slow assets less time to queue their pipelines, so keep the default when the game allows it.
- A minimized window does not stop the wait: on Windows it succeeds at once, though nothing is on screen. See [Minimized windows](#minimized-windows).
- A shader that fails to compile counts as finished, so the wait does not hang. The error says how many pipelines failed, and `failed_pipelines` in `drive/status` lists each failed pipeline's label, shader paths, and error text.
- A `screenshot` taken while any pipeline has failed to compile still saves its image, but counts in `screenshots_failed` and exits 1, because the image may be blank. A game with known, harmless pipeline failures sets `allow_failed_pipelines: true` on `InputDriverPlugin`. That does not change `wait_until_drawn`'s own check.
- With no renderer (no `RenderPlugin`), the command records an error and the script continues.
- It checks the pipelines queued so far. Pipelines only queue once their assets have loaded, so a slow asset that arrives after the 3 steady frames is not waited for. Something spawned later in the game (a new material) is not covered either: run `wait_until_drawn` again after spawning it.

## Minimized windows

To check a game window from outside the game with Windows calls such as `GetWindowRect` or `ShowWindow`, find it by class and title (`FindWindow("Window Class", "<title>")`), not by a process's main window handle. winit also creates a hidden helper window, 16 by 16 at the top-left corner of the screen with a 0 by 0 drawing area, and a main-window lookup can return it instead of the game window.

`window_os_minimized` is what winit, the library Bevy uses for windows, says about the primary window: `true`, `false`, or `null` when it cannot tell. It is always `null` on Wayland, iOS, Android, and the web, and in a game without winit. `window_minimized` is true when `window_os_minimized` is `true` or `window_size` is `[0, 0]`, which is how Windows reports a minimized window. The size check backs up winit's answer when winit cannot tell. Where winit answers `null` and the size is kept while minimized, `window_minimized` stays false. While minimized, `frame_count` and `render_frame_count` keep rising as usual, and `wait_until_drawn` succeeds even though nothing is on screen (tested on Windows 11 with Bevy 0.20.1). Do not minimize a game under test:

- In one game, a `screenshot` taken while minimized made every later screenshot a 1 by 1 image, with no error. The driver now refuses that screenshot, as the next point says.
- While `window_minimized` is true, the driver refuses a `screenshot`: it captures nothing and records the error `screenshot <path>: window is minimized, skipped`, and the script goes on. Where the field stays false while minimized (where winit answers `null` and the size is kept), the screenshot is still taken.
- Check `window_minimized` before a `wait_until_drawn` in a script that might run while the window is minimized.

To test this on purpose, `window_minimize` and `window_restore` ask Bevy to minimize or restore the primary window (`Window::set_minimized`), then wait one frame. They only send the request: the operating system applies it a few frames later, or not at all. Follow each one with a `wait_frames` and read `window_minimized` in `drive/status` to see what happened. Put a `wait_frames` between a `window_minimize` and a `screenshot` too: in 6 tries on Windows the one frame was enough for the screenshot guard to see the minimized window, but a slower machine may need longer. Without a primary window, or with more than one, each records an error such as `window_minimize: no primary window` and the script goes on.

## Seeds and repeatable tests

For a test to repeat exactly, the game must take all of its randomness from one random generator, built from `DriverSeed` at startup. The driver does not depend on `rand`: it only stores the number.

```rust
fn build_rng(seed: Res<bevy_input_driver::DriverSeed>, mut commands: Commands) {
    let value = seed.0.unwrap_or_else(pick_my_own_seed); // None means the game chooses
    commands.insert_resource(GameRng(StdRng::seed_from_u64(value)));
}
```

Set the seed with `--seed 42` (or `--seed=42`) on the command line, with `InputDriverPlugin { seed: Some(42), ..default() }`, or with the `set_seed` command. The argument wins over the plugin field. The resource exists before your `Startup` systems run. A game may also react to `Changed<DriverSeed>` to reseed after `set_seed`. Pair the seed with `time_fixed_step` so frame timing repeats too.

## Time control

`time_pause`, `time_resume`, and `time_speed` change `Time<Virtual>`, so only code that reads virtual time (including `FixedUpdate`) is affected. `time_fixed_step` switches `TimeUpdateStrategy` to a manual duration per frame, and `time_real` switches it back. `step_frames` remembers whether time was paused, resumes, waits the given number of frames, and restores that state, so a running game keeps running.

## Save and load hooks

Register a save hook and a load hook. Each is either a plain function `fn(&mut World, &Path) -> Result<(), E>` where `E` implements `Display` (such as a save-state crate's `save_to_path` and `load_from_path`), or a one-shot system that takes the command's path as `In<PathBuf>` and returns `Result<(), String>`. Save and load may use different shapes. A returned error is recorded as its `Display` text. Functions and closures must be `Send + Sync + 'static`, and a closure needs typed parameters, such as `|world: &mut World, path: &Path| -> Result<(), std::io::Error> { ... }`. Calling `add_save_hooks` a second time panics at startup with `driver save hooks are registered twice`.

```rust
use bevy_input_driver::DriverAppExt;

// Plain functions: `fn save_to_path(world: &mut World, path: &Path) -> Result<(), SaveError>`
app.add_save_hooks(save_to_path, load_from_path);

// One-shot systems
app.add_save_hooks(save_game_state, load_game_state);

fn save_game_state(In(path): In<PathBuf>, player: Single<&Transform, With<Player>>) -> Result<(), String> {
    std::fs::write(&path, format!("{}", player.translation.x)).map_err(|problem| problem.to_string())
}
```

`save_state` and `load_state` run the matching hook, then end the frame so the game sees the loaded state on the next frame. Success adds an entry such as `loaded saves/slot1.txt` to `state_operations`. A failure, or calling either command with no hooks registered ("no save system registered: call add_save_hooks"), fails the command. The driver records it in `errors` with the command and path in front and counts it in `state_operations_failed`. The script then stops like a failed `expect`, so `quit` exits with code 1. The driver does not check the file before the run, because your hook decides where a path points.

## Checks

A check reads a value from the game. Register an ordinary Bevy system by name. It takes either no `In` at all, or `In<T>` where `T` implements `serde::Deserialize` and is read from the command's `arguments` (`In<serde_json::Value>` takes them as they are). It returns any `serde::Serialize` value, or bevy's `Result<T>`, where an `Err` fails the check with the error's message:

```rust
use bevy_input_driver::DriverAppExt;

app.add_check("player_hp", player_hp)
    .add_check("cell_color", cell_color);

fn player_hp(player: Single<&Health, With<Player>>) -> u32 {
    player.0
}

#[derive(serde::Deserialize)]
struct Cell { column: u32, row: u32 }

fn cell_color(In(cell): In<Cell>, grid: Res<Grid>) -> Result<String> {
    Ok(grid.color_at(cell.column, cell.row).ok_or("no such cell")?.to_string())
}
```

A check that returns `()` or `Ok(())` gives null. Such a check needs a comparison to pass: write `expect name == null` (JSON `"equals": null`), in `expect` and in `wait_until` alike. Without one, `expect` fails and `wait_until` keeps waiting.

The game needs its own `serde = { version = "1", features = ["derive"] }` dependency to derive `Deserialize` and `Serialize`. `BrpResult` (below) is `bevy::remote::BrpResult`.

Mistakes become failed checks with a clear message, never a panic:

- a check without `In` that gets `arguments` other than `null`, nothing, or `{}` fails with `check <name> takes no arguments, got <arguments>`, such as `check five takes no arguments, got {"x":1}`,
- `arguments` that do not deserialize into `T` fail with `check <name> has bad arguments: <serde message>`,
- a system whose parameters cannot be fetched (for example a `Single` that matches no entity, or several) fails with `cannot run check: "<name>": <Bevy's reason>`.

Register checks and targets through the `DriverAppExt` methods `add_check` and `add_target`. Registering a name twice panics at startup with a message naming it, such as `driver check "player_hp" is registered twice` or `driver target "cell" is registered twice`. The one exception is a name that belongs to a built-in check or target (`resource`, `component`, `hovered_entities`, `exists`, `clipboard`, and the target `name`): your registration replaces the built-in and logs an info line naming it, in whichever order you add it and the driver plugin.

A check cannot return `Result<T, String>`. That type is itself serializable and would silently become `{"Ok": ...}`, so it is a compile error ("type annotations needed"). Return bevy's `Result<T>`, or convert the error with `.map_err(BevyError::from)`.

`expect` ends the current frame, then runs the check at the start of the next one, so the check sees how the game reacted to every command before it. The check fails when:

- it returns an error,
- the comparison you gave does not hold for the returned value (see below),
- it returned null or false and you gave no comparison, or
- no check has that name (the message lists the registered names).

Give at most one comparison key per `expect`; with none, a returned null or false fails and any other value passes. To accept null or false, compare with `equals`. Two comparison keys are a parse error naming both.

| Key | Passes when the returned value | Failure message |
| --- | --- | --- |
| `equals` | equals it (numbers match by value, so `5` equals `5.0`, at any depth inside arrays and objects; everything else must match exactly; `"equals": null` expects null) | `expected 5, got 3` |
| `not_equals` | does not equal it, by the same rule (`"not_equals": null` is allowed) | `expected not 0, got 0` |
| `contains` | is text with this text inside it (case-sensitive), or a list with an item that equals it by the same rule as `equals`; any other value fails | `expected contains "Bought", got "Sold"` |
| `less_than`, `at_most`, `greater_than`, `at_least` | is a number that is below, at or below, above, or at or above the number given | `expected at least 3, got 2` |
| `within` (only together with `equals`) | is at most this straight-line distance from `equals`: for one number, the difference; for equal-length lists of numbers, the square root of the summed squared differences | `expected within 0.5 of [14,3.25], got [14.9,3.25] (distance 0.9)` |

The ordering keys need numbers on both sides: a bound that is not a number is a parse error, and a returned value that is not a number fails with `(ordering needs numbers)`. `within` must be finite and at least 0, and lists of different lengths or non-numbers fail. For example:

```jsonl
{"command":"expect","check":"player_hp","at_least":3}
{"command":"expect","check":"player_pos","equals":[14,3.25],"within":0.5}
{"command":"expect","check":"enemy_count","not_equals":0}
{"command":"expect","check":"last_message","contains":"Bought"}
```

Each result is added to `checks` in `drive/status` with `check`, `passed`, `value` (the value the check returned, if any), and `message` (why it failed, at most 1000 characters, such as `expected 5, got 3`). A failure is also recorded in `errors` as `expect <name>: <message>` (with the script line in front inside a script; see [Stopping on the first failure](#stopping-on-the-first-failure)) and adds 1 to `checks_failed`. By default the first failure stops the run; after `on_failure continue` the queue continues, so one run reports every failure. `drive/clear` does not reset `checks_failed`.

Return an error from a check instead of panicking. A panic, such as an `unwrap()` on a missing resource, crashes the game with a non-zero exit code, and nothing is recorded in `checks`.

`quit` exits with code 1 if `checks_failed` is above 0, and so does the end of a launch script. The exit code reaches the operating system only if `main` returns the `AppExit` from `App::run()`: write `fn main() -> AppExit { App::new() ... .run() }`.

### Reading states, resources, and components without a check system

`app.add_driver_state::<GameState>()` registers a check named after the type's short name (`GameState` for `my_game::GameState`; module path and generic arguments are cut off). It returns the current state as its `Debug` text: a unit variant gives `"Playing"`, a variant with data gives text such as `"Level(3)"`. While `State<GameState>` does not exist (not entered yet, or a sub-state that is off) the check fails with `GameState does not exist right now`. The type must be a Bevy `States`; the game's Bevy needs the `bevy_state` feature (on in Bevy's default features) to use `add_driver_state`. It also lists the state in `drive/list`. Calling it again for the same state type does nothing. Two different state types with the same short name share one check name, so registering the second one panics like any other duplicate check name.

```jsonl
{"command":"expect","check":"GameState","equals":"Playing"}
```

The state check gives `Debug` text (`"Level(3)"`), while the `resource` and `component` checks below give reflect-serialized JSON (`{"Level":3}`). A unit enum variant reads the same (`"Playing"`) in the state check and in `resource` or `component`; only variants with data differ.

Two built-in checks read reflected data. The type must derive `Reflect` and carry `#[reflect(Resource)]` or `#[reflect(Component)]`. Bevy auto-registers non-generic `Reflect` types (the `reflect_auto_register` feature, on in Bevy's default features); generic types, or builds without that feature, also need `app.register_type::<T>()`. `type` is the short or the full type path. When one short name is shared by a resource and a component, each check picks the one it can read; two resources (or two components) with the same short name are ambiguous and need the full path.

- `resource` with `{"type":"Volume","path":".0"}` reads that resource. `path` is optional and uses Bevy's reflection path syntax (`.field`, `.0`, `[2]`).
- `component` with `{"entity":"Player","type":"Health","path":".current"}` reads that component. `entity` is a `Name` string, an `{"entity_named":"Player"}` marker, or an entity ID number. The `Name` lookup finds an entity even when it is `Disabled`, while the built-in `Name` target skips `Disabled` entities when an enabled one has the name.

The value comes back as plain JSON through Bevy's reflection serializer: a unit enum variant is a string, a struct is an object, and an `f32` keeps its shortest digits (`0.83` reads as `0.83`). Failures say what was wrong: an unknown type (with the reflect requirement), an ambiguous short name (with every full path), a missing resource, an entity without the component, a bad path (with Bevy's message), or a value that cannot be serialized.

```jsonl
{"command":"expect","check":"resource","arguments":{"type":"Volume","path":".0"},"equals":0.83,"within":0.02}
{"command":"expect","check":"component","arguments":{"entity":"Player","type":"Health","path":".current"},"at_least":1}
```

A third built-in check, `exists`, tells whether an entity with a `Name` exists:

- `exists` with `{"name":"Menu Root"}` is `true` when one or more entities have exactly that `Name`, and `false` otherwise. Matching is exact and case-sensitive. Entities with the `Disabled` component do not count. A missing or non-string `name`, or any other argument, is a check error. Text form: `expect exists(name="Menu Root") == false`, or `wait_until exists(name="Menu Root") == true timeout_seconds=5s`.
- `exists` with `{"text":"New Game"}` is `true` when a visible UI text matches (see [Text on screen](#text-on-screen)). Give exactly one of `name` and `text`. Text form: `expect exists(text="New Game") == true`.

A fourth built-in check, `visible`, tells whether the entity with a `Name` is visible:

- `visible` with `{"name":"PlayButton"}` is `true` when the one entity with that `Name` (or path, as for `exists`) is visible in the hierarchy, as its `InheritedVisibility` says. It is `false` when the entity is hidden or has the `Disabled` component. With the `ui` feature it is also `false` when the entity or any ancestor is a UI node with `Display::None`, the same rule a click uses. Bevy works out visibility each frame, so the answer is right only after the first drawn frame: send `wait_until_drawn` first. Text form: `expect visible(name=PlayButton) == true`.
- It fails, instead of returning `false`, when no entity has the name (the message lists the names that exist), when several do, and when the entity has no `InheritedVisibility`: `entity "X" has no visibility (no InheritedVisibility component)`.

A check you register yourself under the name `resource`, `component`, `exists`, or `visible` replaces the built-in one and logs an info line naming it, whether you register it before or after adding the driver plugin.

### Built-in check: hovered_entities

The driver registers one check itself, `hovered_entities`. It reads bevy_picking's `HoverMap` and returns the names of the entities a pointer hovers over as an array of strings, for example `{"command":"expect","check":"hovered_entities","arguments":{"pointer":"touch","id":2},"equals":["Grid layer"]}`.

- Arguments: leave them out or give `{"pointer":"mouse"}` for the mouse, or `{"pointer":"touch","id":2}` for that touch pointer (the same `id` key as the `touch` command). Any other shape is an error that names these shapes.
- Order: nearest first by picking depth, with ties sorted by name. Depths from different cameras are not strictly comparable.
- Names: an entity with a `Name` shows that name. A window without a `Name` shows `window`. bevy_picking counts the window as hovered wherever nothing else is, so a pointer over empty space returns `["window"]`. Any other entity shows Bevy's entity ID text, such as `12v1`, which can change with spawn order. Give each entity you test its own `Name`, because two entities with the same name look the same in the list.
- A pointer that exists but hovers over nothing returns `[]`. A pointer that does not exist is an error such as `no pointer touch 5; pointers: mouse, touch 2`. A touch pointer exists only while its touch is active, so an `expect` after the touch ends or is canceled gets this error, not `[]`.
- A pointer that has captured an entity reports only that entity, even when others are under it, because bevy_picking puts only the captured entity in the `HoverMap`.
- A game that does not run bevy_picking fails with `hovered_entities needs bevy_picking: no HoverMap resource (add DefaultPlugins or PickingPlugin)`.
- A blocking layer (`Pickable { should_block_lower: true }`) keeps the entities below it out of the list, because the `HoverMap` leaves them out.
- A check you register yourself under the name `hovered_entities` replaces the built-in one, whether you register it before or after adding the driver plugin.

### Built-in check: clipboard

The `clipboard` check reads the game's `Clipboard` resource, the same one `clipboard_set` writes (see [Clipboard](#clipboard)). Use it to test that the game copies text:

```text
clipboard_set ""
click "Name field"
key_down ControlLeft
key_tap KeyA
key_tap KeyC
key_up ControlLeft
wait_until clipboard timeout_seconds=2s
expect clipboard == "Ada"
```

- It takes no arguments and returns the clipboard's text as a string.
- It returns null when the clipboard is empty or holds something other than text, such as an image. Empty text counts as null because Bevy's in-game clipboard reads as empty text before anything is copied, while the operating system clipboard reports no text. So a script can't tell an empty copy from no copy.
- Start a copy test with `clipboard_set ""`. A bare `wait_until clipboard` then waits until the game copies something, instead of passing at once on text left from earlier.
- It fails when the game has no `ClipboardPlugin`, when the clipboard is locked by another app, or when the read is not ready yet. `wait_until` retries these errors until its timeout.
- With Bevy's `system_clipboard` feature, it reads your real clipboard. A script that reads it before any `clipboard_set` sees whatever you copied last, which could be a password, and that text then shows in `drive/status`, in the console, and in failure messages.
- A check you register yourself under the name `clipboard` replaces the built-in one, whether you register it before or after adding the driver plugin.

### Log notes

`log "player ended at {player_position}"` writes a note that a test run can show afterwards. It ends the frame first, like `expect`, then reads each named check, writes an `info!` line such as `input driver log: scripts/x.drive:17: player ended at [13.12,3.25]`, and adds `{"id","source","line","text"}` to the `notes` list in `drive/status` (the latest 50, oldest first; `drive/clear` leaves it alone).

- Each pair of braces holds only the name of a check that takes no arguments. `{{` and `}}` write a literal brace; an unclosed `{` or a lone `}` is a parse error.
- A string value is written without quotes, anything else as compact JSON.
- Reading a check for a note is not an `expect`: it adds nothing to `checks` and never counts in `checks_failed`.
- A name that matches no registered check fails the command, with the same message as an unknown check in `expect`, and counts in `logs_failed`, so `quit` exits with code 1. The failed command writes no `notes` entry, so values from other placeholders on that line are not kept. A check that exists but returns an error when the log reads it is written inline as `{player_position: error: <message>}`, and the command passes.

## Targets

A target lets a script name a position by what is there, such as "grid cell 3, 5", instead of by pixel coordinates. Scripts that use targets keep working when the window size, font size, or layout changes.

Register an ordinary Bevy system by name. It takes either no `In`, or `In<T>` where `T` implements `serde::Deserialize` and is read from the target object's other keys (`In<serde_json::Value>` takes them as they are). It returns a logical window position as `Vec2`, or bevy's `Result<Vec2>`:

```rust
use bevy_input_driver::DriverAppExt;

app.add_target("cell", cell_center);

#[derive(serde::Deserialize)]
struct Cell { column: u32, row: u32 }

fn cell_center(In(cell): In<Cell>, grid: Res<GridLayout>) -> Result<Vec2> {
    Ok(grid.cell_center(cell.column, cell.row).ok_or("no such cell")?)
}
```

A target without `In` fails with `target "<name>" takes no arguments, got <arguments>` when the target object has keys other than `target`, so a script's `drive/status` error reads `click: target "origin" takes no arguments, got {"size":3}`. Arguments that do not deserialize into `T` fail with `click: target "<name>" has bad arguments: <serde message>`. As with checks, `Result<Vec2, String>` is not accepted: return bevy's `Result<Vec2>`.

Then write a target object where a position goes:

- `mouse_move`, `click`, and `touch` take `"at": {"target":"cell","column":3,"row":5}` in place of `x` and `y`. Giving `at` together with `x` or `y` is rejected.
- `drag` and `touch_drag` take a target object in place of either `[x, y]` in `from` and `to`, such as `"from":{"target":"cell","column":1,"row":1},"to":[400,300]`. `by` is always plain numbers, never a target.

The key `target` holds the name, so your system never receives an argument called `target`. Every other key is passed through unchanged.

The driver asks your system for the position when the command is about to run, not when the script is read, so a target follows whatever moved earlier in the script. A `drag` asks for both ends once, before it starts. This costs one extra frame per command that uses a target. `drive/status` does not report `idle` while that request is pending.

A target fails when no target has that name, your system returns an error, or it returns a position that is not a finite number. The failure is recorded in `errors` as `<command>: <reason>` (with the script line or command id in front; see [Stopping on the first failure](#stopping-on-the-first-failure)), adds 1 to `targets_failed` in `drive/status`, and sends none of that command's input. Like any failure, it stops the run unless `on_failure continue` is in effect. `quit` exits with code 1 if `targets_failed`, `checks_failed`, `remote_calls_failed`, `drawn_waits_failed`, `logs_failed`, `reads_failed`, `state_operations_failed`, `screenshots_failed`, `inputs_failed`, `clipboard_operations_failed`, `window_operations_failed`, `time_operations_failed`, or `script_clears_failed` is above 0.

### Built-in Name target

No game code is needed to point at an entity with a `Name`. A bare string in any position slot (`at`, `from`, `to`) is that entity:

```json
{"command":"click","at":"New Game"}
{"command":"drag","from":"square","to":"button","frames":12}
{"command":"click","at":{"target":"name","name":"New Game","fraction":[0.9,0.5]}}
```

The string is shorthand for the built-in target `{"target":"name","name":"New Game"}`. The object form also takes `fraction`, `[fx, fy]` with each from 0 to 1, default `[0.5, 0.5]`, measured from a UI node's top-left corner. The position is in logical window pixels. For a UI node it is the node's point; for any other entity with a `GlobalTransform` it is that position projected through the one active camera that renders to the primary window, and a `fraction` there is an error. The match is the exact `Name` first; see [Text on screen](#text-on-screen) for the fallback to visible text. The Name target skips `Disabled` entities when an enabled entity has the name (it reports "disabled" only when every match is `Disabled`), while the `component` check may still find a `Disabled` one.

When several entities share a `Name`, write a path: `{"command":"click","at":"Inventory/Slot 0"}` clicks the `Slot 0` somewhere inside `Inventory`. Each part before the last must be the `Name` of an ancestor, nearest first. Unnamed ancestors and ancestors with other names in between are skipped. A string that is exactly an entity's `Name`, slash included, is tried first. If that and the path both match, the lookup fails and names both. The same rule applies to `region` names, the `exists` check, and `entity_named` markers. See [Name paths](docs/script-format.md#name-paths).

With several active cameras on the primary window, the driver keeps the cameras that draw the entity's render layers, then drops a UI-only camera (`IsDefaultUiCamera` or a `UiTargetCamera` target) if it is drawn above all the others. It ignores cameras that cannot project the point while another can. If the rest still disagree on the point, pick one by its `Name`: `name(name="Player", camera="WorldCamera")` in a `.drive` script, or `"camera":"WorldCamera"` in the object form. The full rules are in [docs/script-format.md](docs/script-format.md).

It fails, with a message naming the `Name`, when no entity has it, several do (the message gives the count and entity IDs, or the full path of each match for a path), the entity is hidden (`InheritedVisibility` false) or `Disabled`, it has neither a UI node nor a `GlobalTransform`, `fraction` is outside 0 to 1, no active camera renders to the primary window, no camera draws the entity's render layers, or the cameras left disagree on the point and no `camera` is given. A game that registers its own target called `name` replaces the built-in one and logs an info line naming it.

#### Text on screen

A button needs no `Name`. When no `Name` matches, `click "New Game"` looks for visible UI text with the same string. `{"target":"ui_text","text":"New Game"}` (text form: `click ui_text(text="New Game")`) looks at text only. The text of a `Text` is its own text plus its `TextSpan` descendants, in order. The match is exact and case-sensitive after trimming spaces at both ends, and hidden nodes are skipped. The point is the center of the nearest ancestor that is a button (a node with the accessibility role Button, which every Bevy button has, `Hovered`, or the older `Interaction`), or the text node when there is none. It is an error when several different nodes have the text. Regions accept both forms. Details: [Text on screen](docs/script-format.md#text-on-screen). Both forms need the `ui` feature.

The crate feature `ui` is on by default. It lets the Name target read UI nodes (`bevy_ui`) and use `fraction`. A game without UI can drop it with `bevy_input_driver = { git = "...", default-features = false }`: Name targets then work only for entities with a `GlobalTransform`, and `fraction` is an error saying it needs the `ui` feature.

`scripts/demo_targets.jsonl` and `scripts/demo_names.jsonl` click and drag in the demo with names and no pixel positions.

## Remote calls

`remote` lets a script call any BRP method the game serves, such as Bevy's built-in `world.mutate_resources`, or a method you added with `add_remote_method`. The driver calls the method inside the game, the same way a BRP request over HTTP would, so a script can set up game state that no input could reach. `params` is handed to the method unchanged, except that entity names are replaced by IDs (see [Entities by name](#entities-by-name)). Leaving it out or writing `null` both give the method no params.

The command ends the frame, calls the method, and ends the frame again. The game has reacted to every earlier command before the call, and game systems see the change from the next command on. The method's reply becomes the `value` of the command's result and is printed after `=`. The printed line cuts it at 100 characters, but `drive/status` keeps the whole reply. A `null` reply shows nothing. The reply is not compared. A large reply, such as a `world.query` over many entities, stays in `drive/status` until 200 newer results replace it, so prefer a narrow query. To compare a value, use `expect` with a check.

- Refused when the script is read: an empty `method`, and any method starting with `drive/`, because a script that called `drive/clear` would erase itself. In a launch file, this stops the run with exit code 2. In `drive/send`, the whole batch is rejected.
- Failures when the command runs: no method has that name (the error lists the registered names), the method is a watching method such as `world.get_components+watch` (these send updates continuously and never finish), the remote methods are not set up (the app has no `RemotePlugin`), or the method returns an error. A failure is recorded in `errors` as `remote <method>: <message>` (with the script line or command id in front; see [Stopping on the first failure](#stopping-on-the-first-failure)), with the BRP error code where there is one. It adds 1 to `remote_calls_failed` in `drive/status` and, like any failure, stops the run unless `on_failure continue` is in effect. `quit` exits with code 1 if `remote_calls_failed` is above 0. `drive/clear` does not reset it.
- A method that panics is not caught. The game crashes with a non-zero exit code, and nothing is recorded in `errors` or `remote_calls_failed`. In your own methods, return an error instead of panicking.
- Entity IDs: methods such as `world.mutate_components` need an entity ID, which a script cannot know before the game runs. Write `{"entity_named":"..."}` in its place (see [Entities by name](#entities-by-name)). Don't write a fixed ID: IDs depend on spawn order, so a fixed ID can change the wrong entity after the game changes what it spawns.
- Resource and component names are full type paths, such as `my_game::Score`. The type must derive `Reflect` with `#[reflect(Resource)]` or `#[reflect(Component)]`.

Try `cargo run --example driver_demo -- --drive-script scripts/demo_remote.jsonl` (exits 0) and `scripts/demo_remote_fail.jsonl` (exits 1).

## Entities by name

A script cannot know entity IDs before the game runs, and IDs change when the game spawns things in a different order. Instead, write an object with the single key `entity_named` where an entity ID goes:

```json
{"command":"remote","method":"world.mutate_components","params":{"entity":{"entity_named":"button"},"component":"my_game::ToggleButton","path":".is_green","value":true}}
```

The driver replaces it with the ID of the entity whose `Name` is exactly that text, as a number in the form Bevy's remote protocol uses (`Entity::to_bits`).

- Where it works: anywhere in `remote` params, in `expect` check `arguments`, and in the values of a target object's other keys, at any depth inside objects and arrays. It does not work in the `equals` value of `expect`.
- When: just before the command runs, not when the script is read, so an entity spawned by an earlier command is found.
- Matching is exact and case-sensitive: `"Button"` does not match an entity named `button`.
- Only an object with no other keys is replaced. `{"entity_named":"button","note":1}` reaches the method, check, or target unchanged. Markers do not nest: `{"entity_named":{"entity_named":"button"}}` fails because the outer value is not a string.
- Disabled entities are found too, so a script can look up an entity with Bevy's `Disabled` component to enable it again. A disabled entity and an enabled entity with the same name count as several matches.
- Failures: no entity has that name (`no entity named "button" (named entities now: ...)`, listing the names that exist), several entities have it (`3 entities are named "button"; give each a unique Name`), or the value is not a string (`entity_named must be a string, got 5`). The command does not run. The failure is counted the same way as other failures of that command: in `remote_calls_failed` for `remote`, as a failed check in `checks_failed` for `expect`, and in `targets_failed` for a target, so `quit` exits with code 1.

Give each entity that your scripts look up by name a unique `Name`. Try `cargo run --example driver_demo -- --drive-script scripts/demo_entity_named.jsonl` (exits 0) and `scripts/demo_entity_named_fail.jsonl` (exits 1).

## Game BRP methods

Because the driver owns `RemotePlugin`, add your own BRP methods through the driver:

```rust
app.add_remote_method("game/score", read_score_method);

fn read_score_method(In(_params): In<Option<Value>>, score: Res<Score>) -> BrpResult {
    Ok(json!(score.0))
}
```

You can call `add_remote_method` before or after adding `InputDriverPlugin`. The methods are served while the driver is active, or when the game adds its own `RemotePlugin` (before or after the call) and the driver is idle. An idle driver without a game `RemotePlugin` serves nothing and does not warn. If the driver is active but no `RemotePlugin` exists at startup, a warning names the methods that are not served. Names starting with `drive/` are reserved for the driver: they are refused and an error is logged. Any other name that is already taken, such as `world.query`, is replaced, and a warning is logged.

## Gotchas

- `wait_seconds` uses wall-clock time, so it keeps counting while virtual time is paused. `wait_frames` counts rendered frames and also keeps running.
- `Time<Virtual>` clamps each frame's advance to its max delta (250 ms by default). A `time_fixed_step` above that raises the max delta to the step, and `time_real` restores the game's own max delta (250 ms by default).
- Real input is blocked once a script loads or a live command arrives (see [Blocking real input](#blocking-real-input)), so it does not mix with injected input. Send `real_input` with `blocked` set to false to play by hand.
- Only one `RemotePlugin` may exist. An active driver adds it unless the game added its own first (see the top of this file); adding it after the driver panics. Add your own methods with `add_remote_method`.
- Screenshot paths are relative to the process working directory. Parent folders are created. Use a `.png` extension, since the format follows the extension.
- The `drive/*` methods run in `Update`, so a paused or unfocused game that stops updating also stops the driver.
- Commands with no primary window are skipped and an error is recorded.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option, the same as Bevy.

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this work, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
