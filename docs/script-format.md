# The `.drive` text script format (design spec)

Status: design approved. The parser exists (`src/text_script.rs`), `--drive-script` picks it for `.drive` files, and `drive/send` accepts `.drive` text lines. This document adds a format and breaks nothing.

## 1. Goal and audience

Add a second script format next to JSON Lines: plain text, one command per line, meant to be typed and read by people.

It is for three readers:

- Script writers, who write scripts by hand and want less punctuation than JSON.
- The AI agent, which writes short scripts and reads them back. Fewer quotes and braces means fewer typos.
- Test runners, which only see the result: exit codes, errors, and screenshots. They need a parse error that names the file and line.

JSON Lines stays. It is the wire format for client tools (the `drive/*` BRP methods, the Rust and Python harnesses). The text format is only a nicer way to write the same commands. Every text line maps one to one onto the same `DriverCommand` enum, so there is one set of semantics and no behavior that exists in only one format.

Files ending in `.drive` use the text format. Files ending in `.jsonl` stay JSON Lines. The launch flag `--drive-script <path>` picks the parser from the extension.

### Sending text over BRP

`drive/send` takes `.drive` lines as strings, one command per string, mixed freely with JSON command objects in the same array:

```json
{"jsonrpc":"2.0","id":1,"method":"drive/send","params":["key_tap Space hold_frames=3",{"command":"quit"},"expect player_hp >= 3"]}
```

A string holds one line (a line break is an error, and a blank or comment-only string is an error since it holds no command). A parse error keeps the `command N: ...` form and adds the column, for example `command 1: column 1: unknown command "key_tapp"; did you mean "key_tap"?`. `tools/drive.py send 'key_tap Space'` passes an argument that does not start with `{` or `[` as such a string, and `tools/drive.py send-file script.drive` sends the file's non-blank, non-comment lines the same way and maps an error back to the file line.

## 2. Design decisions this spec follows

- Command words are exactly the JSON command names (`key_tap`, `click`, `wait_frames`, `expect`, and so on). One command per line.
- Main values are positional, in a fixed order per command. Optional fields are `name=value`, using the exact JSON field names.
- One value grammar everywhere: `[x, y]` is a pixel position, `"Quoted text"` is an entity by `Name`, and `word(key=value, ...)` is a game-registered target or check.
- `expect` takes at most one comparison: `==`, `!=`, `<`, `<=`, `>`, `>=`, `contains VALUE`, or `within N of VALUE`.

## 3. Lexical rules

### Lines and comments

- A script is UTF-8 text. Lines end with a line feed or a carriage return plus line feed.
- A blank line is ignored. A line with only spaces and tabs is blank.
- `#` starts a comment, either as the first non-blank character of a line or after a command. A `#` inside a quoted string does not start a comment.
- The JSON Lines loader skips whole-line comments that start with `//` or `#`, even with spaces before them. A comment after the JSON on the same line is an error, so put it on its own line above. The text format has one comment style: only `#` starts a comment, and `//` does not.
- A command never spans lines. A long line stays long. Continuation lines are not supported (see Settled question 4).

### Whitespace

Spaces and tabs separate tokens. The amount does not matter. Inside `[...]`, `(...)`, and `{...}` whitespace around commas and brackets is optional. The comparison operators `==`, `!=`, `<=`, `>=`, `<`, and `>` always need whitespace on both sides. `expect hp>=3` is an error; write `expect hp >= 3`.

### Tokens

| Token | Form | Notes |
| --- | --- | --- |
| Bare word | letters, digits, `_`, `-`, `.`, `/`, `:`, `\` after the first character, starting with a letter or `_` | A string with no quotes: `Space`, `Left`, `started`, `button_is_green`. Case matters. |
| Quoted string | `"..."` | Any text. Needed for spaces, an empty string, `#`, or anything that is not a bare word. |
| Integer | `42`, `-7` | Optional leading `-`. No `+`, no thousands separators. |
| Float | `0.5`, `-3.25`, `1e3` | Needs digits on both sides of the point: `.5` and `5.` are errors. |
| Boolean | `true`, `false` | Lowercase only. |
| Null | `null` | Lowercase only. |
| Duration | `5s`, `250ms`, `1.5s` | A number followed at once by `s` or `ms`. See below. |
| List | `[a, b, c]` | JSON brackets, commas between items. Items can be any value. |
| Object | `{"key": value}` | Raw JSON object, parsed as JSON. See below. |
| Call | `word(key=value, ...)` | A target or a check with arguments. |

### Quoted strings and escapes

A quoted string ends at the next unescaped `"`. The escapes are exactly the JSON ones: `\"`, `\\`, `\/`, `\n`, `\r`, `\t`, `\b`, `\f`, and `\uXXXX`. Any other backslash sequence is an error. A raw line break inside quotes is an error, since a command never spans lines.

### Bare words and where they become something else

A bare word is a string unless the field's type says otherwise. `true`, `false`, and `null` are never strings when bare; write `"true"` to get the text. A word that parses as a number is a number, so `type_text 123` types the number as text `123` because that field is a string, while `expect build == 007` is an error (leading zeros are rejected, quote it as `"007"`).

The type of the field decides what a number or word becomes. When a string field receives an integer or float token, the original source text is used (`type_text 42` types `42`). When a number field receives a bare word, it is an error.

### Objects

Raw JSON object literals `{...}` are allowed as a value anywhere a value is allowed. They are parsed with the JSON rules (double-quoted keys, JSON escapes) and may span only one line. Their main uses are `remote` params and check arguments that need nesting, which `word(key=value)` cannot express. They are allowed everywhere; see Settled question 1.

### Durations

A duration token (`5s`, `250ms`) is accepted only where the field is a time in seconds or milliseconds. Elsewhere it is an error.

| Field | Unit of the JSON number | Duration accepted | Conversion |
| --- | --- | --- | --- |
| `wait_seconds` `seconds` | seconds, `f32`, 0 to 3600 | `5s`, `250ms` | `250ms` becomes `0.25` |
| `wait_until_drawn` `timeout_seconds` | seconds, `f32` | `30s`, `500ms` | `500ms` becomes `0.5` |
| `wait_until` `timeout_seconds` | seconds, `f32` | `5s`, `500ms` | `500ms` becomes `0.5` |
| `time_fixed_step` `milliseconds` | milliseconds, `f64`, above 0 to 10000 | `16ms`, `0.016s` | `0.016s` becomes `16.0` |

A plain number in these fields is allowed and means the field's own unit, exactly as in JSON: `wait_seconds 5` equals `wait_seconds 5s`. Frame counts are never durations. Conversion is plain division or multiplication by 1000 in `f64`, then narrowed to the field type; a result that falls outside the field's rules (for example `timeout_seconds` of `0s`) is rejected by the same check JSON uses.

## 4. Value grammar

### Positions

A position slot is any of: `at` (on `mouse_move`, `click`, `touch`) and `from` and `to` (on `drag` and `touch_drag`).

Instead of `to`, `drag` and `touch_drag` can take `by`, an `[dx, dy]` offset in logical pixels from the start position. Write it as a named field, `drag "Volume Handle" by=[100, 0]`; the offset is only ever a pair of numbers, never a name or target. Give exactly one of `to` and `by`; giving both or neither is rejected when the line is parsed, before the script runs.

| Text | Meaning | JSON |
| --- | --- | --- |
| `[140, 80]` | Pixel position, logical pixels | `{"x":140,"y":80}` for `click`, `mouse_move`, `touch`; `[140,80]` for `from` and `to` |
| `"Start"` | Entity with `Name` "Start", its center (built-in `name` target) | `"Start"` for an `at`, `from`, or `to` slot; the object form `{"target":"name","name":"Start","fraction":[0.9,0.5]}` adds options (see Settled question 2) |
| `name(name="Start", fraction=[0.9, 0.5])` | A point inside the UI node named "Start": `fraction` is `[x, y]` from its top-left corner, 0.0 to 1.0, for UI nodes only (the built-in `name` target with options) | `{"target":"name","name":"Start","fraction":[0.9,0.5]}` |
| `name(name="Player", camera="WorldCamera")` | A world entity (no UI node) projected through the camera with `Name` "WorldCamera"; the built-in `name` target with options | `{"target":"name","name":"Player","camera":"WorldCamera"}` |
| `ui_text(text="New Game")` | The button or node that shows this visible UI text (built-in `ui_text` target) | `{"target":"ui_text","text":"New Game"}` |
| `cell(column=3, row=5)` | Game-registered target `cell` with arguments | `{"target":"cell","column":3,"row":5}` |
| `cell` | Target with no arguments (bare word in a position slot) | `{"target":"cell"}` |

A world entity is projected through an active camera that renders to the primary window. With several, the driver keeps the cameras whose render layers meet the entity's (none left is an error), then drops a camera used only for UI (`IsDefaultUiCamera` or a `UiTargetCamera` target, `ui` feature) when its `order` is above every other remaining camera's. Cameras that cannot project the point are ignored while another can. It uses the first camera (lowest `order`) when all the rest give the same point (within 0.5 pixels). Otherwise it fails and lists the cameras, and `camera="Name"` picks one. A UI node refuses `camera`.

The `"Quoted text"` position form needs no game code: the driver registers the built-in `name` target. A game that registers its own target called `name` replaces it (registering any other name twice panics at startup).

#### Text on screen

A button needs no `Name` to be clicked. `click "New Game"` looks for a `Name` first, as before. Only when no `Name` matches does it look for visible UI text with the same string. `click ui_text(text="New Game")` looks at text only. A region takes the text too: `screenshot shots/menu.png region="Options"` (a `Name` first, then text), or the raw JSON object form below for text only. The call form works too: `screenshot shots/menu.png region=ui_text(text="Options")`.

- The text of a `Text` entity is its own text followed by the text of all its `TextSpan` descendants, in hierarchy order.
- The match is exact and case-sensitive, after spaces are trimmed at both ends of both sides.
- Hidden nodes are skipped (`InheritedVisibility` false, or `Display::None` on the text or an ancestor). If only hidden nodes match, the lookup fails and says the text is hidden.
- The position is the center of the nearest ancestor of the text, the text entity itself included, that is a button: a node with the accessibility role Button (every Bevy button has it), `Hovered`, or the older `Interaction`. With no such ancestor, it is the center of the text node. Disabled and hidden checks apply to that node.
- If several different nodes show the text, the lookup fails and lists them. Several texts inside one button are fine, because they all lead to that button.
- A `Name` always wins. If nothing matches by `Name` or by text, the error says so and suggests the closest `Name` or text. It also lists the visible UI texts, sorted, at most 10, each cut to its first 40 characters plus `...`: `no entity named "Nwe Game" and no UI text "Nwe Game"; did you mean "New Game"? (UI texts now: "New Game", "Options")`.
- `ui_text` takes only `text`, a non-empty string. Any other argument is an error that names `text`.
- All of this needs the `ui` feature. Without it, the fallback and `ui_text` are absent.

| Text | JSON |
| --- | --- |
| `click ui_text(text="New Game")` | `{"command":"click","at":{"target":"ui_text","text":"New Game"}}` |
| `screenshot shots/menu.png region={"target":"ui_text","text":"Options"}` | `{"command":"screenshot","path":"shots/menu.png","region":{"target":"ui_text","text":"Options"}}` |

#### Name paths

When several entities share a `Name`, write the path to the one you want: `click "Inventory/Slot 0"` picks the `Slot 0` inside `Inventory`. The rule is the same for the `name` target, the `region` of a screenshot, the `exists` check, and `entity_named` markers (and so for `component(entity=...)`):

- The whole string is tried first. If an entity is named exactly `Inventory/Slot 0`, that is the match.
- Otherwise the string is a path. The last part is the entity's own `Name`. Each earlier part is the `Name` of an ancestor, nearest first. The ancestors need not be direct: unnamed ancestors and ancestors with other names in between are skipped. `"Menu/Inventory/Slot 0"` needs an `Inventory` above the slot and a `Menu` above that. Matching is case-sensitive.
- An empty part (`"/Slot 0"`, `"Inventory/"`, `"A//B"`) is an error that explains the path syntax.
- If both readings match (an entity named `A/B`, and a `B` under an `A`), the lookup fails and names both, so nothing is picked silently.
- If several entities match the path, the error lists each one with its full named path, so you can see what to write. If none match, the error says which part failed and suggests the closest name or path.
- Entities with the `Disabled` component keep their usual rule: they count only when every match is disabled (`exists` ignores them).

Because JSON has two spellings for a pixel position (`x` and `y` keys on `click`, `mouse_move`, and `touch`; an `[x, y]` array on `drag` and `touch_drag`), the text format has one: `[x, y]`. The parser fills `x` and `y` for the first group and the array for the second. The JSON rule "exactly one of `at` or `x` and `y`" holds automatically, because there is one slot.

### Call form

`word(key=value, key=value)` is a name plus named arguments. The keys become a JSON object. Order is kept as written. Empty parentheses `word()` equal the bare `word`. Values inside a call are the same values as everywhere else: numbers, bare words, quoted strings, booleans, null, lists, and objects. Nested calls are not allowed (a call inside a call is an error; use a raw object).

For a position, the word is the `target` name and the arguments are flattened beside it, because `DriverTarget` flattens its arguments. The key `target` inside parentheses is an error, since the JSON format reserves it.

For a check, the word is the `check` name and the arguments become the `arguments` object.

### Entities by name inside arguments

The built-in `entity_named` lookup replaces `{"entity_named":"Square"}` with the entity ID right before the command runs, at any depth in `remote` params, check arguments, and target arguments. In text, write the raw object:

```
expect entity_name(entity={"entity_named": "square"}) == "square"
click entity_center(entity={"entity_named": "button"})
```

A shorter sugar for this is possible; see Settled question 3. It is not part of this version.

### Values in `name=value` fields

Optional fields use the same values: `frames=30`, `button=Right`, `hold_frames=3`, `text="a"`, `cursor=[0, 2]`, `params={"resource": "game::Score"}`.

## 5. The 55 commands

Rules for every table:

- Positional fields come first, in the listed order. Each is required unless marked optional.
- Any field, positional or optional, may also be written as `name=value`. This lets a writer skip a middle field. A field is never given twice.
- Optional fields are `name=value` with the exact JSON field name.
- Key names are Bevy `KeyCode` names (`KeyA`, `Digit1`, `Space`, `Enter`, `ArrowLeft`, `ShiftLeft`). Mouse buttons are `Left`, `Right`, `Middle` (the JSON spelling). Gamepad buttons and axes are snake_case (`south`, `d_pad_up`, `left_stick_x`). Touch phases are snake_case (`started`, `moved`, `ended`, `canceled`). Scroll units are `line` and `pixel`.
- Defaults are the JSON defaults. A missing optional field behaves as a missing JSON key.

### Keyboard

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `key_down` | `key` | `text` | `key_down ShiftLeft` | `{"command":"key_down","key":"ShiftLeft"}` |
| `key_up` | `key` | | `key_up ShiftLeft` | `{"command":"key_up","key":"ShiftLeft"}` |
| `key_tap` | `key` | `text`, `hold_frames` (default 1) | `key_tap Space hold_frames=3` | `{"command":"key_tap","key":"Space","hold_frames":3}` |
| `type_text` | `text` | | `type_text "Hero 1"` | `{"command":"type_text","text":"Hero 1"}` |

### Mouse

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `mouse_move` | position | | `mouse_move [10, 20]` | `{"command":"mouse_move","x":10,"y":20}` |
| `mouse_down` | | `button` (default `Left`) | `mouse_down button=Right` | `{"command":"mouse_down","button":"Right"}` |
| `mouse_up` | | `button` | `mouse_up` | `{"command":"mouse_up"}` |
| `click` | position (optional) | `button` | `click cell(column=3, row=5)` | `{"command":"click","at":{"target":"cell","column":3,"row":5}}` |
| `click` | position (optional) | `button` | `click "Start"` | `{"command":"click","at":"Start"}` |
| `drag` | `from`, and one of `to` or `by` | `button`, `frames` (default 10) | `drag [10, 20] [200, 20] frames=30 button=Right`, or `drag "Volume Handle" by=[100, 0]` | `{"command":"drag","from":[10,20],"to":[200,20],"button":"Right","frames":30}`, or `{"command":"drag","from":"Volume Handle","by":[100,0]}` |
| `scroll` | `x`, `y` (both optional, default 0) | `unit` (default `line`) | `scroll 0 -3 unit=pixel` | `{"command":"scroll","x":0,"y":-3,"unit":"pixel"}` |

`click` with no position clicks where the cursor is, as JSON does with no `at`, `x`, or `y`. `scroll y=-3` skips `x`.

### Touch and gestures

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `touch` | `phase`, position | `id` (default 0) | `touch started [5, 6] id=1` | `{"command":"touch","phase":"started","x":5,"y":6,"id":1}` |
| `touch_drag` | `from`, and one of `to` or `by` | `id` (default: 0, or the lowest free id if 0 is already held as the drag starts running), `frames` (default 10) | `touch_drag [0, 0] [90, 90] frames=20`, or `touch_drag [0, 0] by=[90, 90]` | `{"command":"touch_drag","from":[0,0],"to":[90,90],"frames":20}`, or `{"command":"touch_drag","from":[0,0],"by":[90,90]}` |
| `pinch` | `delta` | | `pinch 0.5` | `{"command":"pinch","delta":0.5}` |
| `rotate` | `delta` | | `rotate -0.25` | `{"command":"rotate","delta":-0.25}` |
| `pan` | `x`, `y` | | `pan 10 -4` | `{"command":"pan","x":10,"y":-4}` |
| `double_tap` | | | `double_tap` | `{"command":"double_tap"}` |

Starting a finger that is already held fails, for `touch` with phase `started` and for `touch_drag` with an explicit `id`. The error names the lowest free id, such as `id=1`, and nothing is injected.

A `touch_drag` reports the finger it used as its result value, `{"id": 1}`, whether the id was given or chosen. The id is chosen when the drag starts running, not when the line is queued.

### Gamepad

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `gamepad_connect` | `gamepad` | | `gamepad_connect 0` | `{"command":"gamepad_connect","gamepad":0}` |
| `gamepad_disconnect` | `gamepad` | | `gamepad_disconnect 0` | `{"command":"gamepad_disconnect","gamepad":0}` |
| `gamepad_button` | `gamepad`, `button`, `value` | | `gamepad_button 0 south 1.0` | `{"command":"gamepad_button","gamepad":0,"button":"south","value":1.0}` |
| `gamepad_axis` | `gamepad`, `axis`, `value` | | `gamepad_axis 0 left_stick_x -0.5` | `{"command":"gamepad_axis","gamepad":0,"axis":"left_stick_x","value":-0.5}` |

### Waiting

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `wait_frames` | `frames` | | `wait_frames 120` | `{"command":"wait_frames","frames":120}` |
| `wait_seconds` | `seconds` (number or duration, 0 to 3600; a larger value fails the script load) | | `wait_seconds 250ms` | `{"command":"wait_seconds","seconds":0.25}` |
| `wait_until_drawn` | | `timeout_seconds` (default 60, number or duration), `settle_frames` (default 3) | `wait_until_drawn timeout_seconds=30s` | `{"command":"wait_until_drawn","timeout_seconds":30.0}` |
| `wait_until` | check (bare word or call), then at most one comparison | `timeout_seconds` (default 10, above 0 and at most 3600, number or duration) | `wait_until GameState == Playing timeout_seconds=5s` | `{"command":"wait_until","check":"GameState","equals":"Playing","timeout_seconds":5.0}` |

`wait_until` runs the check once per frame until it passes, using the same check and comparison forms as `expect` (section 6). The check can be any registered check, including the `GameState` check `add_driver_state` registers and the built-in resource and component checks. With no comparison it keeps waiting while the check returns null or false, and ends on any other value. The time limit is wall-clock time. An unknown check name fails at once; other errors keep retrying until the timeout. On a timeout it records one failed check result such as `wait_until GameState == "Playing": timed out after 5s; last value "NameEntry"` (or `last error: ...` when the check only gave errors). Like any failure, it stops the script unless `on_failure continue` is in effect, and `quit` exits with code 1.

While any of these waits, `drive/status` shows it under `waiting`, with the time or frames left and, for `wait_until`, the last value or error.

### Window

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `screenshot` | `path` | `region` (a UI node's `Name`, a call such as `ui_text(text="Options")`, or `[x, y, width, height]`), `padding` (logical pixels, 0 or more, default 0) | `screenshot shots/menu.png` | `{"command":"screenshot","path":"shots/menu.png"}` |
| `screenshot` with a region | `path` | `region`, `padding` | `screenshot shots/inv.png region="Inventory Panel" padding=8` | `{"command":"screenshot","path":"shots/inv.png","region":"Inventory Panel","padding":8}` |
| `screenshot` with a region call | `path` | `region`, `padding` | `screenshot shots/opt.png region=ui_text(text="Options")` | `{"command":"screenshot","path":"shots/opt.png","region":{"target":"ui_text","text":"Options"}}` |
| `screenshot` with a dotted path | `path` | | `screenshot ./shots/menu.png` | `{"command":"screenshot","path":"./shots/menu.png"}` |
| `window_minimize` | | | `window_minimize` | `{"command":"window_minimize"}` |
| `window_restore` | | | `window_restore` | `{"command":"window_restore"}` |
| `focus` | `focused` | | `focus false` | `{"command":"focus","focused":false}` |
| `resize` | `width`, `height` | | `resize 800 600` | `{"command":"resize","width":800,"height":600}` |

A path with a space, `#`, or a character outside the bare-word set must be quoted. `shots/menu.png` is a bare word because `/` and `.` are allowed in bare words. A bare word must start with a letter or `_`, so other fields need quotes for text that starts with `.` or a digit. Path fields (`path` in `screenshot`, `save_state`, `load_state`, `file_hover`, and `file_drop`) also take unquoted paths that start with `.`, `..`, or a digit, such as `./shots/menu.png`, `../out/menu.png`, or `2024/shot.png`. The path is used exactly as written. A path that starts with `~` is an error, because `~` is not expanded to your home folder; use a relative or full path.

A screenshot `region` can be:

- A UI node by `Name`: a bare string (when no `Name` matches, visible UI text with that string is tried), `{"target":"name","name":"Inventory Panel"}`, or `{"target":"ui_text","text":"Options"}` for text only. In a text line, the call forms `name(name="Inventory Panel")` and `ui_text(text="Options")` mean the same as those objects. A call to a target that only gives a point (such as `cell(...)` or a game-registered target) parses but fails when it runs. The region is the smallest box around the node's four transformed corners, in logical pixels, so a rotated node gets its bounding box. It is looked up when the command runs, not when the capture completes, so a node that moves in between is cropped where it was. Clipping by a parent node and scroll containers is ignored: only the window edge clips, and `clipped` means that. Both the `name` point target and regions give logical window pixels, with `UiScale` taken out.
- Pixels: `[x, y, width, height]` in logical pixels, origin top left, with width and height above 0 (text form: `screenshot shots/top.png region=[0, 0, 320, 120]`).

A non-UI entity or a game-registered target only gives a point, so it fails with `region needs a UI node or [x, y, width, height]` and what was found; a failed Name lookup counts in `targets_failed`, so `quit` exits with code 1. Padding is added on every side, then the region is clipped to the window. A clipped region is reported with `clipped: true` in `screenshots_saved` of `drive/status`, next to the final `region` and the saved file's `image_size`. `screenshots_saved` keeps the latest 50 entries, and `screenshots_saved_count` counts every saved screenshot. The `region` in that record is an array `[x, y, width, height]`, while the screenshot command's result value uses an object `{x, y, width, height}`. A region fully outside the window, a window resized between the request and the capture, or a capture of 1 by 1 pixels or less (a minimized window) records an error and writes no file. Edges round outward to whole pixels after the scale factor is applied. Without the `ui` feature, a Name region fails with a message saying so, and pixel regions still work.

When a `screenshot` command finishes, its result in `drive/status` and `drive/wait` has a `value`: `{"path": "shots/menu.png", "region": {"x": 0, "y": 0, "width": 320, "height": 120}, "clipped": false}`. `path` is the path as given. `region` is the part kept, in logical window pixels after padding and clipping, and is `null` for a full-window screenshot. `clipped` is true when the region was cut to fit the window. The value is worked out when the command runs, before the file is written, from the window size of the last frame, so a resize earlier in the same frame is not reflected. If the capture fails later, the error is recorded in `errors`.

### Files and IME

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `file_hover` | `path` | | `file_hover "my save.json"` | `{"command":"file_hover","path":"my save.json"}` |
| `file_drop` | `path` | | `file_drop saves/a.json` | `{"command":"file_drop","path":"saves/a.json"}` |
| `file_hover_cancel` | | | `file_hover_cancel` | `{"command":"file_hover_cancel"}` |
| `ime_enable` | | | `ime_enable` | `{"command":"ime_enable"}` |
| `ime_preedit` | `text` | `cursor` (list of two byte offsets, or `null`) | `ime_preedit "ni" cursor=[0, 2]` | `{"command":"ime_preedit","text":"ni","cursor":[0,2]}` |
| `ime_commit` | `text` | | `ime_commit "你"` | `{"command":"ime_commit","text":"你"}` |
| `ime_disable` | | | `ime_disable` | `{"command":"ime_disable"}` |

### Clipboard

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `clipboard_set` | `text` | | `clipboard_set "pasted text"` | `{"command":"clipboard_set","text":"pasted text"}` |
| `clipboard_restore` | | | `clipboard_restore` | `{"command":"clipboard_restore"}` |

To read the clipboard, use the built-in `clipboard` check (section 6).

### Control

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `real_input` | `blocked` | | `real_input true` | `{"command":"real_input","blocked":true}` |
| `release_all` | | | `release_all` | `{"command":"release_all"}` |
| `quit` | | | `quit` | `{"command":"quit"}` |
| `on_failure` | `action` (`stop`, `continue`, or `continue_expects`) | | `on_failure continue` | `{"command":"on_failure","action":"continue"}` |
| `set_seed` | `seed` | | `set_seed 42` | `{"command":"set_seed","seed":42}` |

#### Stopping on the first failure, and `always`

A failure is a failed `expect`, a `wait_until` that timed out, a target that could not be resolved, a `remote` call that failed, a `wait_until_drawn` that timed out, a `log` or `read` that names an unknown check, or a `save_state` or `load_state` that failed. By default the first failure stops the run:

- Every queued command that is not marked `always` is dropped. Each one gets a result with the outcome `skipped` and the message `skipped after the failure at <path>:<line>` (`command <id>` over `drive/send`), and adds 1 to `commands_skipped` in `drive/status`.
- Everything the driver holds (keys, buttons, touches, gamepad inputs, a file hover, IME state, and injected focus) is released, as `drive/clear` does.
- The commands marked `always` then run in order, for cleanup such as a final screenshot.
- A launch script then exits with code 1 once those commands are done, even though its `quit` line (or the one added at the end of the script) was skipped. Over BRP a stop drops the queued rest the same way and does not quit, unless a launch script is still queued: a stop that drops or keeps any command from a launch script quits by itself, whoever sent the failing command.
- Every `quit` first waits until no screenshot is pending, for at most 5 seconds. On the cap it records an error naming the pending paths and exits anyway. A `quit` right after a `screenshot` therefore needs no `wait_frames` before it; existing `wait_frames` lines stay harmless.

`on_failure stop`, `on_failure continue`, and `on_failure continue_expects` choose the mode. The command takes effect when it runs, in queue order, and stays until another `on_failure` changes it. Under `continue`, a failure only records its message and counts; every command still runs, and `quit` exits with code 1 if any failure was counted. Under `continue_expects`, a failed `expect` or `read` is recorded and counted and the run goes on, so one run reports every wrong value. Any other failed command (a click on a missing target, a timed out `wait_until`, a failed `log`, and so on) stops the run exactly like `stop`: the rest is skipped, and the commands marked `always` still run. A failure stops the run (under `stop` and `continue_expects` alike) only when it is counted against a command. Some errors, such as a missing renderer or a failed input injection, are only recorded in `errors` and stop nothing.

`always` is a marker, not a command. In a `.drive` file it is a word before the command, as in `always screenshot out/after.png`. In JSON it is the top-level key `"always": true` on any command object, as in `{"command":"screenshot","path":"out/after.png","always":true}`; the default is `false`. `always always ...` and a line with only `always` are parse errors.

| Example text | Equivalent JSON |
| --- | --- |
| `on_failure stop` | `{"command":"on_failure","action":"stop"}` |
| `on_failure continue_expects` | `{"command":"on_failure","action":"continue_expects"}` |
| `always screenshot out/after.png` | `{"command":"screenshot","path":"out/after.png","always":true}` |
| `always quit` | `{"command":"quit","always":true}` |

### Time

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `time_pause` | | | `time_pause` | `{"command":"time_pause"}` |
| `time_resume` | | | `time_resume` | `{"command":"time_resume"}` |
| `time_speed` | `factor` (above 0 to 1000) | | `time_speed 2.0` | `{"command":"time_speed","factor":2.0}` |
| `time_fixed_step` | `milliseconds` (number or duration, above 0 to 10000) | | `time_fixed_step 16ms` | `{"command":"time_fixed_step","milliseconds":16.0}` |
| `time_real` | | | `time_real` | `{"command":"time_real"}` |
| `step_frames` | `frames` | | `step_frames 120` | `{"command":"step_frames","frames":120}` |

### State

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `save_state` | `path` | | `save_state saves/before_bug.ron` | `{"command":"save_state","path":"saves/before_bug.ron"}` |
| `load_state` | `path` | | `load_state saves/before_bug.ron` | `{"command":"load_state","path":"saves/before_bug.ron"}` |

Both run the hook your game registered with `add_save_hooks`. The driver does not check the file before the run, because the hook decides where a path points. A command fails when no hooks are registered, the hook cannot run, or the hook returns an error, such as a missing file. A failure is counted in `state_operations_failed` of `drive/status`, stops the script like a failed `expect`, and makes `quit` exit with code 1.

### Checks

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `expect` | check (bare word or call), then at most one comparison | none (the comparison replaces `equals` and its siblings) | `expect item_count(kind=Sword) == 2` | `{"command":"expect","check":"item_count","arguments":{"kind":"Sword"},"equals":2}` |

Section 6 covers `expect` in full.

### Log

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `log` | `text` | | `log "player ended at {player_position}"` | `{"command":"log","text":"player ended at {player_position}"}` |

`log` writes a note that a script reader, an AI agent, or a test runner can read later. It writes an `info!` line such as `input driver log: scripts/x.drive:17: player ended at [13.12,3.25]` and adds an entry to the `notes` list of `drive/status`: the command's `id`, `source`, and `line` (as in `results`) and the filled-in `text`. The list keeps the latest 50 entries, oldest first.

A name in braces is replaced by the value of the check with that name, read when the command runs. Only checks that take no arguments can be named, and the braces hold the name and nothing else. A string value is written without quotes; any other value is compact JSON, such as `[13.12,3.25]`. Write `{{` and `}}` for a literal `{` and `}`; an unclosed `{` or a lone `}` is a parse error. Reading a check for a note is not an `expect`: it adds nothing to `checks` and never counts in `checks_failed`. In a launch script, a name that no check has stops the run before it starts, with code 2 (see section 7). Sent over `drive/send`, the same unknown name fails the `log` command instead, like an unknown check in `expect`; it counts in `logs_failed` of `drive/status`, so a `quit` exits with code 1. A check that exists but returns an error right now is written inline as `{player_position: error: <message>}`, and the command passes. Like any command, `log` is skipped after an earlier failure unless it is marked `always`.

### Read

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `read` | check (bare word or call), and no comparison | none | `read GameState` | `{"command":"read","check":"GameState"}` |
| `read` with a call | check call | none | `read resource(type=Score, path=".points")` | `{"command":"read","check":"resource","arguments":{"type":"Score","path":".points"}}` |

`read` runs a check once and records its value. It never passes or fails: it takes the same check forms as `expect` but no comparison, and a comparison after the check is a parse error that names `read`. The value goes in the new `value` field of the command's entry in `results` (absent for every other command), and `read` writes an `info!` line such as `input driver read: scripts/x.drive:4: GameState = "Playing"`, with the value as compact JSON. The console result line also ends with ` = <value>` (cut at 100 characters). Reading a check is not an `expect`: it adds nothing to `checks` and never counts in `checks_failed`. In a launch script, a name that no check has stops the run before it starts, with code 2 (see section 7). Sent over `drive/send`, the same unknown name fails the `read` command and adds the error to `errors`, prefixed with where the command came from; it counts in `reads_failed` of `drive/status`, so a `quit` exits with code 1. A check that exists but returns an error right now leaves the command `ok` with no `value`, and `message` holds `error: <problem>`. Like any command, `read` is skipped after an earlier failure unless it is marked `always`. Over `tools/drive.py send --wait`, each read prints a line `read <text> = <value>`.

### Frames

Input commands end the frame, so the game sees their input before the next command runs. Before an `expect`, `read`, or `log`, the driver ends the frame once, so the game reacts to earlier input first. Consecutive `expect`, `read`, and `log` lines then run in the same frame and see the same moment: three `read` lines in a row read the same frame of a moving animation. The next command of another kind starts on the following frame. A failure that stops the script stops the row at that line, and the lines after it are skipped; lines marked `always` then run on the next frame. Under `on_failure continue` (or `continue_expects`, for a failed `expect` or `read`), the row keeps going in the same frame.

### Remote

| Command | Positional | Optional | Example text | Equivalent JSON |
| --- | --- | --- | --- | --- |
| `remote` | `method` | `params` (any value, normally an object) | `remote world.mutate_resources params={"resource": "game::Score", "path": ".points", "value": 7}` | `{"command":"remote","method":"world.mutate_resources","params":{"resource":"game::Score","path":".points","value":7}}` |

`world.mutate_resources` is a bare word because `.` is allowed. A method that is not a bare word is quoted. The JSON rules still apply: the method must not be empty or start with `drive/`.

The method's reply becomes the `value` of the command's result and is printed after `=`. The printed line cuts it at 100 characters, but the result keeps the whole reply. A `null` reply leaves the result without a `value`. The reply is not compared.

## 6. `expect` and comparisons

Grammar:

```
expect CHECK [COMPARISON]

CHECK      = word | word(key=value, ...)
COMPARISON = == VALUE | != VALUE | < NUMBER | <= NUMBER | > NUMBER | >= NUMBER
           | contains VALUE | within NUMBER of VALUE
```

| Text | JSON keys added to the `expect` object |
| --- | --- |
| `expect player_hp` | none (fails on a returned null or false, passes on any other value) |
| `expect player_hp >= 3` | `"at_least":3` |
| `expect player_hp > 3` | `"greater_than":3` |
| `expect player_hp <= 3` | `"at_most":3` |
| `expect player_hp < 3` | `"less_than":3` |
| `expect state == Playing` | `"equals":"Playing"` |
| `expect state != Menu` | `"not_equals":"Menu"` |
| `expect last_message contains "Bought"` | `"contains":"Bought"` |
| `expect player_pos within 0.5 of [14, 3.25]` | `"equals":[14,3.25],"within":0.5` |
| `expect cursor == null` | `"equals":null` |

These JSON keys (`equals`, `not_equals`, `contains`, `less_than`, `at_most`, `greater_than`, `at_least`, `within`) are the JSON form of each comparison. An `expect` or `wait_until` takes at most one of them, except that `within` goes with `equals`.

Rules:

- Exactly one comparison per line. Two comparisons, or a comparison and `within` together, are an error: `expect hp >= 3 <= 9` fails to parse. Use two lines for a range.
- Ordering comparisons (`<`, `<=`, `>`, `>=`) work on numbers only. The returned value and the right-hand side must both be numbers; otherwise the check fails with a type message.
- `within N of X` means `equals=X, within=N`. It is the straight-line distance: on one number it is the absolute difference; on number lists of equal length it is the Euclidean distance. If float rounding pushes the distance past `N` by a few units in the last digit (relative to the largest number involved), the check still passes, so `0.1 within 0.3 of 0.4` passes. Lists of different lengths, or non-numbers, fail. `N` must be a number zero or greater.
- `==` and `!=` compare numbers by numeric value and everything else exactly, as `equals` does today. `== null` expects null.
- `contains X` passes when the returned value is text that has the text `X` inside it (case-sensitive), or a list with an item that equals `X` by the same rule as `==`. `X` must be text when the value is text. Any other returned value fails with `contains needs text or a list`.
- A bare `expect name` fails when the check returns null or false and passes on any other value, as JSON does without `equals`. To accept null or false, write `expect name == null` or `expect name == false`. A check that returns `()` or `Ok(())` gives null, so it needs `== null` (JSON `"equals": null`) in `expect` and in `wait_until`.
- `wait_until CHECK [COMPARISON]` takes the same check and comparison forms, with the same rules and the same JSON keys. A bare `wait_until name` keeps waiting while the check returns null or false, and ends on any other value.
- The right-hand side of `==`, `!=`, `contains`, and `within ... of` is any value (number, word, string, list, object). The right-hand side of the ordering operators must be a number token. An unquoted word that looks like a number (`3`) is a number.

Failure messages come from the same comparison code the JSON `expect` uses, so both formats word them alike. A failure in `errors` starts with the script path as given on the command line, the line number, and the line's original text. The same prefix is used for a failed `wait_until`, a failed target, a failed `remote` call, a `wait_until_drawn` that timed out, and a failed `save_state` or `load_state`. Examples of what the status `errors` list shows:

```
scripts/menu.drive:14: expect player_hp >= 3: expected at least 3, got 2
scripts/menu.drive:15: expect item_count(kind=Sword) == 2: expected 2, got 1
scripts/menu.drive:16: expect player_pos within 0.5 of [14, 3.25]: expected within 0.5 of [14, 3.25], got [14.9, 3.25] (distance 0.9)
scripts/menu.drive:17: expect state != Menu: expected not "Menu", got "Menu"
```

A non-number on the right of `<`, `<=`, `>`, or `>=` is a parse error (section 7), not a check failure.

The failing line is shown in its original text form. A JSON Lines script shows the JSON line as the text. A command sent over `drive/send` has no line, so its prefix is `command <id>: <text>: <reason>` (for example `command 7: expect state == Playing: expected "Playing", got "Menu"`), where the text is the text line of a string item or the compact JSON of an object item. `drive/send` replies with the ids of the commands it queued.

Every queued command also gets one entry in the `results` list of `drive/status`: `{"id":17,"source":"scripts/menu.drive","line":9,"text":"expect GameState == Playing","outcome":"failed","message":"..."}`. The outcome is `ok`, `failed`, or `skipped`; `message` is null when the outcome is `ok` (except for a `read` whose check returned an error, which is `ok` with the message `error: <problem>`), and `line` is null for `drive/send`. A `read` adds `"value"` with what it read, a `screenshot` adds its path and region, and a `remote` adds the method's reply unless it is `null`. No other command has that key. The list keeps the latest 200 results, oldest first.

### Built-in checks: state, resource, component, exists, visible, and clipboard

The driver offers six ways to read game data without a check system written by the game. They are ordinary checks, so every comparison above works on them.

- A `States` type registered with `app.add_driver_state::<GameState>()` is a check named after the type's short name. It returns the `Debug` text of the current state. The state also shows in the `states` list of `drive/list`, which lists every check, target, state, and named entity the game offers.
- `resource(type=NAME, path=PATH)` reads a reflected resource. `path` is optional.
- `component(entity=NAME, type=NAME, path=PATH)` reads a reflected component on the entity with that `Name`. `path` is optional.
- `exists(name=NAME)` is `true` when one or more entities have exactly that `Name` (case-sensitive), and `false` otherwise. Entities with the `Disabled` component do not count, unlike the `Name` lookup used by `component(entity=...)`, which finds them. A missing or non-string `name`, or any other argument, is a check error.
- `exists(text=TEXT)` is `true` when a visible UI text matches, by the rules in [Text on screen](#text-on-screen). Give exactly one of `name` and `text`; giving both or neither is a check error naming both.
- `visible(name=NAME)` is `true` when the one entity with that `Name` (or path) is visible in the hierarchy, as its `InheritedVisibility` says, and `false` when it is hidden or has the `Disabled` component. With the `ui` feature it is also `false` when the entity or any ancestor is a UI node with `Display::None`, as for a click. Visibility is worked out each frame, so script a `wait_until_drawn` first. It fails, rather than returning `false`, when no entity has the name (the message lists the names that exist), when several do, and when the entity has no `InheritedVisibility`.
- `clipboard` takes no arguments and returns the clipboard's text, or null when the clipboard is empty or holds no text. It fails when the game has no `ClipboardPlugin` or the clipboard can't be read. To test a copy, run `clipboard_set ""` first, so a bare `wait_until clipboard` waits for the copy instead of passing on old text.

| Text | JSON |
| --- | --- |
| `expect GameState == Playing` | `{"command":"expect","check":"GameState","equals":"Playing"}` |
| `expect resource(type=Volume, path=".0") within 0.02 of 0.83` | `{"command":"expect","check":"resource","arguments":{"type":"Volume","path":".0"},"equals":0.83,"within":0.02}` |
| `expect component(entity=Player, type=Health, path=".current") >= 1` | `{"command":"expect","check":"component","arguments":{"entity":"Player","type":"Health","path":".current"},"at_least":1}` |
| `expect exists(name="Menu Root") == false` | `{"command":"expect","check":"exists","arguments":{"name":"Menu Root"},"equals":false}` |
| `expect exists(name="Inventory/Slot 0") == true` | `{"command":"expect","check":"exists","arguments":{"name":"Inventory/Slot 0"},"equals":true}` |
| `expect exists(text="New Game") == true` | `{"command":"expect","check":"exists","arguments":{"text":"New Game"},"equals":true}` |
| `expect visible(name=PlayButton) == true` | `{"command":"expect","check":"visible","arguments":{"name":"PlayButton"},"equals":true}` |
| `expect clipboard == "Ada"` | `{"command":"expect","check":"clipboard","equals":"Ada"}` |
| `expect last_message contains "Bought"` | `{"command":"expect","check":"last_message","contains":"Bought"}` |

`component` takes the entity as a plain `Name` string, so no `entity_named` object is needed. The type must derive `Reflect` and have `#[reflect(Resource)]` or `#[reflect(Component)]`.

## 7. Errors

A script is parsed completely before anything runs, as JSON Lines is today. The first bad line stops loading. Nothing runs, and the process exits with code 2 (`SCRIPT_NOT_RUN_EXIT_CODE`, the same code as an unreadable or invalid JSONL script). Code 1 stays for a command that fails while the script runs. The full list of exit codes is at the end of this section.

A parse error reports the file, line, column, what was found, and what was expected. The column is one-based and counts characters, not bytes. It is omitted only if the error concerns the whole line.

Format:

```
script tests/drive/menu.drive line 7 column 12: expected a duration or number, found "soon"
```

Examples:

```
script a.drive line 3 column 1: unknown command "key_tapp"; did you mean "key_tap"?
script a.drive line 4 column 13: key_tap needs a key such as KeyA or Space after the command
script a.drive line 5 column 18: unknown field "hold_frame" for key_tap; fields are key, text, hold_frames
script a.drive line 6 column 20: expected a number for "frames", found bare word "ten"
script a.drive line 8 column 9: unterminated string, a quote opened here has no closing quote on this line
script a.drive line 9 column 22: expect takes one comparison; found a second one "<=" here
script a.drive line 10 column 7: a duration like 5s is not accepted for "frames"
script a.drive line 11 column 1: .drive files hold one command per line; found text after the command at column 30
script a.drive line 12 column 7: always needs a command after it, such as always screenshot out/after.png
script a.drive line 13 column 8: always takes one command; found a second "always" here
script a.drive line 14 column 9: unknown key "I"; did you mean "KeyI"?
```

A failed command is not a parse error: it is reported at run time with the prefix described in section 6, and code 1 is the exit code of a run that stopped on a failure.

Rules:

- Value errors that JSON already checks (a frame count of 0, `x` without `y`) use the existing messages after the line and column prefix. The text format adds only syntax errors.
- An unknown name for a key, mouse button, gamepad button, gamepad axis, touch phase, or scroll unit gets a short message that names the kind and suggests the closest name: first a match that ignores case (`space` finds `Space`), then a match after adding a known prefix (`I` finds `KeyI`, `1` finds `Digit1`, `up` finds `ArrowUp`), then the closest spelling. Names stay case-sensitive; the suggestion is never accepted for you. With no close match, a key or gamepad button points at `KeyCode` or `GamepadButton` in the Bevy docs, and the other kinds list their few names. In a `.drive` file the column is the value's; in JSON Lines the message names the command and field instead:

  ```
  script a.jsonl line 4: key_tap field "key": unknown key "I"; did you mean "KeyI"?
  ```
- Unknown command and unknown field messages list the valid names and may suggest the closest one.
- A missing script file or unreadable file keeps the existing `cannot read file` message and exit code 2.
- `Display` for the loader error prints the path as given.

### Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Every command ran and none failed. |
| 1 | A command failed while the script ran. Every failure counter in `drive/status` (`checks_failed`, `targets_failed`, `remote_calls_failed`, `drawn_waits_failed`, `logs_failed`, `reads_failed`, `state_operations_failed`, `screenshots_failed`, `inputs_failed`, `clipboard_operations_failed`, `window_operations_failed`, `time_operations_failed`, `script_clears_failed`) turns a `quit` into this code. |
| 2 | The script could not be used, so nothing ran. |
| 3 | The game exited before the script finished. |
| 101 | The game panicked. This is Rust's own code; the driver does not change it. |

- The end of a launch script quits, exactly like a `quit` line, so `quit` is optional. A script whose last command is `quit` gets no second one.
- After the script parses, and before any command runs, the driver checks every name that must be registered: the check in `expect`, `wait_until`, and `read`, each `{check}` placeholder in `log`, and the target kind in every position or region (`click cell(column=3)` names the target `cell`). Each unknown name is reported with the script path and line, and a close match is suggested. All of them are listed, not only the first, and the run exits with code 2.
- Entity names (`click "New Game"`) are not checked this way, because the entities spawn later. They fail at run time with code 1, as do names sent over `drive/send` and `remote` method names.
- Code 3 means the game wrote its own exit, or its last window closed, before the script reached its `quit`. The error names the script line still running (`running line: t.drive:6`), or else the next line that had not started: `the game exited before the script finished; next line: t.drive:7`. If the game exited with its own error code (1 or higher), that code is kept, so code 3 only appears when the game's own exit was a success.

```
script a.drive line 8: unknown check "button_is_gren"; did you mean "button_is_green"?
script a.drive line 9: unknown target "no_such_target"; registered targets: entity_center, name
```

### Run report

`--drive-report <file>` (or `--drive-report=<file>`) makes the driver write one JSON file when the run ends, so a test runner can read it instead of the console output. Folders above the file are created. The file is pretty-printed.

```json
{"version": 1,
 "script": "tests/drive/02_inventory.drive",
 "verdict": "fail",
 "exit_code": 1,
 "seed": 42,
 "failure": {"kind": "check", "line": 5, "text": "expect player_health == 80", "message": "expected 80, got 100"},
 "counts": {"commands": 12, "passed": 11, "failed": 1, "skipped": 0, "checks": 4, "screenshots": 2},
 "screenshots": [{"path": "open.png", "file": "tests/drive/out/02_inventory/open.png", "line": 7}],
 "duration_seconds": 2.4}
```

| Verdict | Exit code | When |
| --- | --- | --- |
| `pass` | 0 | A `quit` ran and nothing failed. |
| `fail` | 1 | A `quit` ran and a command, check, target, or screenshot failed. |
| `not_run` | 2 | The script could not be used. |
| `exited_early` | 3 | The game exited before the script reached its `quit`. |

- A `quit` waits for pending screenshots first, so the report lists every screenshot that was saved. A panic writes no report, so a missing file means the game crashed. If the report cannot be written, the driver prints the reason to stderr and the exit code does not change.
- `version` is the report format version, currently 1. `script` is the `--drive-script` path as given, or null when there is no script (a live run over BRP that ends with `quit`). `seed` is the seed in effect (`--seed`, the plugin field, or `set_seed`), or null. `exit_code` is the code the driver sets. For `exited_early` it is 3 even when the game's own error code wins, as described under exit codes above.
- `failure` is null on `pass`. On `fail` it is the first command that failed: its script `line` (null for a live command), its `text`, and its `message`. When no command failed but the run still failed, such as a screenshot that could not be saved, `line` and `text` are null and `message` is the first recorded error. Only when there is neither is it the first skipped command. On `not_run` it is the load problem: `line` is the script line when the problem has one, `text` is null, and `message` is the problem. On `exited_early` it is the script line that was running or next, with its `text` and a `message`.
- `failure.kind` is one of these words, so a runner need not guess from the text:
  - `check`: a failed `expect`, in either format.
  - `command`: any other failed command, or the first skipped command when nothing failed.
  - `screenshot`: a screenshot that could not be saved.
  - `error`: any other recorded driver error, or a failed run with no further detail.
  - `script`: the script did not run (`not_run`).
  - `exited`: the game exited early (`exited_early`).
- `counts.commands` is the number of commands with a recorded result. The `quit` that ends the run is not counted, because the run exits before its result is recorded. `passed` counts commands that ended `ok`. `failed` counts commands that failed. `skipped` counts commands dropped before they ran: after a failure that stops the script, or by `drive/clear`, which marks every pending command skipped (so a live run that clears its queue reports them here). `passed` plus `failed` plus `skipped` is `commands`. `checks` counts `expect` commands, including `always expect`; `wait_until` is not counted. `screenshots` counts files written.
- `screenshots` has one entry for each file written, in order. `path` is the path as given, `file` is where it was written, and `line` is the script line, or null for a live screenshot.
- `duration_seconds` is wall-clock time from when the driver plugin was built (app start) to when the report is written.

`--drive-screenshot-dir <dir>` (or `--drive-screenshot-dir=<dir>`) saves every screenshot with a relative path under `<dir>`, and creates the folders. A screenshot named `open.png` goes to `<dir>/open.png`. An absolute path is not changed. The `value.path` in a screenshot command's result, and the paths in `drive/status`, stay as given.

## 8. Worked example

A menu flow regression test, with `Name`-based targets and a state check. The `state` check and `Playing` value are game-registered.

`tests/drive/menu.drive`:

```
# Menu flow regression test.
set_seed 42
wait_until_drawn timeout_seconds=30s

click "New Game"                 # the built-in Name target
wait_frames 5
click "Hero name"
type_text "Aria"
key_tap Enter
wait_frames 10

expect state == Playing
expect hero_name == "Aria"
expect player_hp >= 3
expect player_pos within 0.5 of [14, 3.25]

drag cell(column=1, row=1) cell(column=4, row=1) frames=20
expect item_count(kind=Sword) == 0

screenshot shots/menu_after.png
quit
```

The same script as JSON Lines, `tests/drive/menu.jsonl`:

```
{"command":"set_seed","seed":42}
{"command":"wait_until_drawn","timeout_seconds":30.0}
{"command":"click","at":"New Game"}
{"command":"wait_frames","frames":5}
{"command":"click","at":"Hero name"}
{"command":"type_text","text":"Aria"}
{"command":"key_tap","key":"Enter"}
{"command":"wait_frames","frames":10}
{"command":"expect","check":"state","equals":"Playing"}
{"command":"expect","check":"hero_name","equals":"Aria"}
{"command":"expect","check":"player_hp","at_least":3}
{"command":"expect","check":"player_pos","equals":[14,3.25],"within":0.5}
{"command":"drag","from":{"target":"cell","column":1,"row":1},"to":{"target":"cell","column":4,"row":1},"frames":20}
{"command":"expect","check":"item_count","arguments":{"kind":"Sword"},"equals":0}
{"command":"screenshot","path":"shots/menu_after.png"}
{"command":"quit"}
```

The JSON version above leaves out the comments and the blank-line grouping, and needs about a third more characters.

## 9. Out of scope

- Labels, jumps, and loops. There is no flow control.
- Includes, imports, and macros. One file is one script.
- Variables and arithmetic.
- A separate `drive/script` method that takes a whole script in one string. (`drive/send` with text lines is in scope; see "Sending text over BRP" in section 1.)
- Changing the JSON format, except the comparison keys already being added.
- Auto-converting between `.drive` and `.jsonl`. A converter tool is a possible later todo.

## 10. Settled questions

The user accepted the recommendation in each item below on 2026-11-30. Each item keeps its options as a record of what was considered.

1. Raw JSON objects as values. Options: (a) allow `{...}` anywhere a value is allowed; (b) allow it only for `params` and call arguments; (c) never, use calls only. Chosen: (a). Reason: `remote` params are often nested (`world.mutate_components`), and a one-line escape hatch to JSON avoids growing a second nested syntax.
2. JSON for the `"Name"` position. Options: the object form only; or a bare JSON string. Chosen (N2): a bare string in any position slot (`at`, `from`, `to`) means the entity by `Name`, and the object form `{"target":"name","name":"Start","fraction":[0.9,0.5]}` is the built-in `name` target for options. Both resolve through one code path. The text form is unchanged.
3. Sugar for entities by name inside arguments. Options: (a) none, use `{"entity_named":"x"}`; (b) `@"x"` expands to that object; (c) `entity("x")`. Chosen: (a) now and revisit after seeing real scripts, since quoted text must stay a plain string in arguments.
4. Line continuation. Options: none (long lines stay long); trailing `\`; allow a call or list to span lines inside brackets. Chosen: none for this version, because one command per line keeps error line numbers and diffs simple.
5. Bare word set. I allow `/`, `.`, `:`, `-`, and `\` so paths and method names need no quotes. A Windows path with spaces still needs quotes. Option: narrower set (only `_ - .`) with quotes for paths. Chosen: the wider set, since `screenshot shots/a.png` is the most common line.
6. Case of scroll units and touch phases. JSON uses snake_case for these and `Left`, `Right`, `Middle` for buttons. I copied JSON exactly. Option: accept any case in text. Chosen: exact JSON spelling, with a "did you mean" hint on a near miss.
7. Position given by name: `x=` and `y=` keys. I removed them in text (only `[x, y]`). Option: also accept `x=10 y=20`. Chosen: not accepting, to keep one spelling.
8. Settled: `touch` needs a position in text, because the JSON loader requires `at` or `x` and `y` for every phase (`position_problem` in `src/commands.rs`).
9. Failure messages show the text line. This needs each command to keep its source line and original text, a small addition to the parsed form. Option: show only line numbers. Chosen: showing the text.
10. Two extra tokens not in the decisions: the `within`, `contains`, and `of` words are reserved after `expect CHECK`. A check named `within` therefore needs parentheses, `within()`. Chosen: accepting this edge case.
11. Duration suffixes. I allow only `s` and `ms`. Options: also `m` and `min`. Chosen: no, since `wait_until_drawn` caps at 3600 seconds and long waits are rare.
12. Whether `.drive` files may also hold `//` comments for parity with `.jsonl`. Chosen: `#` only.
