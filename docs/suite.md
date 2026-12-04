# drive-suite

`drive-suite` runs every `.drive` script in a folder against a game, one at a time. It compares the screenshots with baseline images and prints one result line per script. A CI job needs one command and reads only the exit code, the console, and the files in the out folder.

```sh
cargo build --release --features drive
drive-suite tests/drive --game target/release/my_game --out tests/drive/out --junit tests/drive/out/junit.xml
```

## Install

From a checkout of this repository:

```sh
cargo install --path suite
```

From GitHub:

```sh
cargo install --git https://github.com/halfdeadgames/bevy_input_driver bevy_input_driver_suite
```

Both give you a program named `drive-suite`.

## What the game needs

The suite starts your game with these flags. The driver plugin already handles all of them:

- `--drive-script <file>` runs the script.
- `--seed <number>` seeds the game's random numbers.
- `--drive-off-screen` or `--drive-on-screen` hides or shows the window.
- `--drive-report <file>` makes the game write a JSON report when the run ends. The suite needs it to know how the script ended.
- `--drive-screenshot-dir <folder>` makes the game write relative screenshot paths under that folder.
- The suite runs every game with `--drive-port off`, so it needs no free port and runs scripts side by side without port clashes.
- `--drive-window-size <width>x<height>` is added when `size` is set in `suite.toml`.

Your game must build with the driver plugin turned on, as in the example above. A game that is built without it ignores the flags, writes no report, and shows up as a crash.

## Folder layout

```text
tests/drive/
  suite.toml              optional settings
  01_main_menu.drive      a script
  02_inventory.drive
  02_inventory/           baselines for 02_inventory.drive
    full.png
    menu/open.png         the screenshot path in the script is the path here
  out/                    written by the suite (a different folder with --out)
```

- Scripts are the `*.drive` files directly in the folder. Subfolders are not searched.
- A script that is a link to a file counts. A `.drive` entry the suite cannot use (a name that is not valid UTF-8, or a link that points nowhere) is skipped, and the suite prints `drive-suite: warning: skipped <path>: <reason>` to stderr.
- Script names that are refused before any script runs, with exit code 2: a name that ends with a dot or a space (a file named `..drive` or `report.json..drive`, because Windows drops those characters), a name with a path separator, and a name whose results folder `<out>/<name>` is or holds the suite's own `<out>/report.json` or the `--junit` file (a script `report.json.drive`). The message names the file to rename.
- Scripts run in order of their file names. Name them `01_`, `02_`, and so on to control the order.
- A script's baselines are in a folder with the same name, with the same relative path the script gives to `screenshot`. The script `screenshot menu/open.png` is compared with `<folder>/<name>/menu/open.png`.
- A screenshot path in a script must be relative and must not contain `..`. The suite keeps baselines under the script's folder, and reports a script error for any other path.

## Flags

```text
drive-suite <folder> --game <binary> [options] [-- <game arguments>...]
```

| Flag | Meaning |
| --- | --- |
| `<folder>` | The folder with the scripts. |
| `--game <file>` | The game's binary. Required. |
| `--out <dir>` | Where results go. Default: `<folder>/out`. |
| `--only <name>` | Run only this script. Use the file name without `.drive`. Can be repeated. An unknown name stops the suite with exit code 2 and suggests close names. |
| `--update-baselines` | Save screenshots as baselines when they are missing or do not match. Prints each file it creates or replaces. |
| `--junit <file>` | Also write a JUnit XML file. |
| `--fail-fast` | Stop after the first script that fails. The scripts not started are listed as not run. |
| `--timeout <seconds>` | How long a script may run before the game is killed. Overrides `suite.toml`. |
| `--tolerance <fraction>` | The fraction of pixels allowed to differ. Overrides `suite.toml`. |
| `--on-screen` | Show the game window. Overrides `window` in `suite.toml`. |
| `-- <arguments>` | Everything after `--` goes to every game run, after the suite's own flags. |

The game runs in the folder you started the suite from. Paths are passed as you gave them.

## suite.toml

The file is optional and lives in the scripts folder. Every key is optional.

```toml
[defaults]
window = "offscreen"          # or "onscreen"
timeout_seconds = 60
screenshot_tolerance = 0.002  # fraction of pixels allowed to differ
pixel_threshold = 2           # a channel differing by at most this (0-255) counts as equal

[seeds]
"01_main_menu" = 1
```

| Key | Default | Meaning |
| --- | --- | --- |
| `window` | `"offscreen"` | Whether the window is shown. |
| `timeout_seconds` | `60` | Whole seconds, at least 1. |
| `screenshot_tolerance` | `0.002` | A fraction from 0 to 1. `0.002` is 0.2% of the pixels. |
| `pixel_threshold` | `2` | 0 to 255. A pixel differs when any of its four channels differs by more than this. |
| `size` | the game's own | `[width, height]`, two whole numbers from 1 to 8192, such as `[1280, 720]`. The game window gets that logical size and a scale factor of 1, so screenshots are exactly that many pixels. |
| `[seeds]` | none | A fixed seed for a script, by script name. |

- A key or table that is not in the list stops the suite with exit code 2. The message is one line with the file, the line number, and the closest known name, such as `tests/drive/suite.toml: line 3: unknown key "timeout" in [defaults]; did you mean "timeout_seconds"?`.
- `size` that is not two whole numbers from 1 to 8192 stops the suite with exit code 2. The message names the value you wrote.
- A seed for a script that does not exist stops the suite with exit code 2. Without this check, a typo would silently use the default seed.
- A seed in the file must fit in a signed 64-bit number (at most 9223372036854775807). TOML cannot hold more.

### Seeds

A script that is not in `[seeds]` gets a stable seed made from its name. The suite takes the 64-bit FNV-1a hash of the name's UTF-8 bytes, then folds it to 32 bits with `hash ^ (hash >> 32)` and keeps the low 32 bits. The seed is at most 4294967295, and it does not change between runs, machines, or Rust versions. The seed is printed on every result line. To reproduce a run by hand, pass it to the game with `--seed`. Any printed seed can be pasted into `[seeds]` to pin it.

## Output

```text
drive-suite: 3 scripts in tests/drive, running one at a time, offscreen
PASS  01_main_menu  seed=1   2 checks, 1 screenshot    1.8s
FAIL  02_inventory  seed=42  screenshot "full.png" differs from baseline: 3.41% of pixels (limit 0.20%)
      baseline: tests/drive/02_inventory/full.png
      actual:   tests/drive/out/02_inventory/full.png
      diff:     tests/drive/out/02_inventory/full.diff.png
      rerun: drive-suite tests/drive --game target/release/my_game --only 02_inventory
FAIL  03_save_load  seed=7   line 5: expect player_health == 80: expected 80, got 100
      log: tests/drive/out/03_save_load/game.log
      rerun: drive-suite tests/drive --game target/release/my_game --only 03_save_load
drive-suite: 1 passed, 2 failed (7.9s)
  02_inventory  screenshot mismatch (full.png)
  03_save_load  check failed (line 5)
```

- Each script prints its line as soon as it ends, so a CI log shows progress.
- Every path the suite prints or stores uses forward slashes, even on Windows.
- A line starts with `PASS` or `FAIL`, the script name, and the seed. A failure puts its most important reason on that line. The indented lines add paths, the log, and a command that reruns only that script.
- The last block repeats only the failures, so a long log still ends with the answer. Scripts that did not run because of `--fail-fast` are listed there too.
- The failure reasons are:
  - `timed out after 60s at line 12: wait_until shop_open == true`: the game did not finish in time and was killed. The line is the script command that was running. The line is left out when the game wrote no progress file (see below).
  - `game exited with code 3 (crash?) at line 12: wait_until shop_open == true`: no report file. The last lines of the log are shown. On Linux and macOS a game ended by a signal is named as killed.
  - `game exited with code 101 (panic) at line 12: wait_until shop_open == true`: the game panicked. When the log holds the panic, an indented line `panic: <message>` comes before the `log:` line.
  - Without a progress file, a crash reads `game exited with code 3 before writing its report (crash?)`, and a panic reads `game exited with code 101 (panic) before writing its report`.
  - `line N: <command>: <message>`: a command in the script failed. The command text and the message are the game's own, such as `line 3: expect button_is_green == true: expected true, got false`.
  - `script error at line N, column M: <message>`: the script could not be used, such as a syntax error or an unknown name. Nothing ran. The column is left out when the game gives none. The suite removes the game's `script <path> line N` prefix, because the line is already named.
  - `the game reported a pass but exited with code 101`: the report says pass, but the game did not exit with code 0 (a panic or error during shutdown, a signal, or a kill), including a nonzero exit code of the game's own after the script passed. The script counts as crashed, its screenshots are not compared, and the last lines of the log are shown.
  - `game exited before the script finished`: the game quit by itself, for example when its window closed.
  - `no baseline for screenshot "<path>" (run with --update-baselines)`
  - `screenshot "<path>" differs from baseline: 3.41% of pixels (limit 0.20%)`
  - A screenshot with a different size than its baseline names both sizes.
- When the game itself fails a script, the screenshots it wrote are listed but not compared.
- When several screenshots fail, the line names the first and the indented lines list each one.

The game writes a progress file while `--drive-report <path>` is set. The file sits next to the report. Its name comes from the report's file stem, so `report.json` gets `report.progress.json`. The game rewrites the file each time a script command starts. It holds one JSON object, such as `{"script": "tests/drive/03_shop.drive", "line": 12, "command": "wait_until shop_open == true"}`.

Commands sent over BRP have no script line. When one starts, the game removes the file it wrote. This way a crash inside that command is not blamed on an older script line. The next script command writes the file again. When the game writes the final report, it deletes the file, but only if it wrote one during this run. So only a game that crashed or was killed leaves a progress file behind. The game overwrites and later deletes the file at that name, so do not keep your own file there. The suite deletes an old progress file before it starts a game. After the game ends, the suite reads the file to name the line. A client tool can read it the same way. If the game cannot write or delete the file, it prints one note to stderr and the run goes on.

### Screenshot comparison

The images are compared as RGBA8. A pixel differs when any channel differs by more than `pixel_threshold`. The script fails when the fraction of differing pixels is more than `screenshot_tolerance`.

On a mismatch the suite writes `<out>/<script>/<name>.diff.png`, where `<name>` is the screenshot path without `.png`. Differing pixels are bright red. The other pixels are the baseline in gray, dimmed to about a third.

With `--update-baselines`, a missing baseline is created and a baseline that does not match is replaced. Each one is printed. A baseline that matches within the tolerance is left alone. Review the new images before you commit them.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Every script passed. |
| 1 | At least one script failed. |
| 2 | The suite could not run: the folder is missing, there are no scripts, the game binary was not found, `suite.toml` is bad, a flag is wrong, `--only` names an unknown script, or `--out` would write over the baselines (it is the scripts folder, or a script's results folder overlaps its baseline folder). |

A message for exit code 2 goes to stderr, starts with `drive-suite: `, and says what to do.

## Files in the out folder

```text
out/
  report.json             the whole suite
  junit.xml               only where --junit points (it can be anywhere)
  01_main_menu/
    report.json           the game's own report for this script
    game.log              the game's output
    open.png              the screenshots the script took
    open.diff.png         only after a mismatch
```

Before each script runs, the suite removes these files from that script's out folder: `report.json`, `report.progress.json`, and `game.log` at the top level, and, at any depth, each `X.diff.png` that has an `X.png` in the same folder. A `.diff.png` with no matching screenshot beside it stays, and so does every other file.

### report.json (the whole suite)

```json
{
  "version": 1,
  "folder": "tests/drive",
  "game": "target/release/my_game",
  "passed": 1,
  "failed": 2,
  "not_run": 0,
  "duration_seconds": 7.9,
  "scripts": [
    {
      "name": "02_inventory",
      "seed": 42,
      "outcome": "fail",
      "reason": "screenshot \"full.png\" differs from baseline: 3.41% of pixels (limit 0.20%)",
      "kind": "screenshot_mismatch",
      "duration_seconds": 2.1,
      "report": "tests/drive/out/02_inventory/report.json",
      "log": "tests/drive/out/02_inventory/game.log"
    }
  ]
}
```

- `outcome` is `pass`, `fail`, or `not_run`.
- `kind` is `pass`, `check_failed`, `script_error`, `crashed`, `timed_out`, `exited_early`, `screenshot_mismatch`, `missing_baseline`, or `not_run` (a script skipped by `--fail-fast`).
- `reason` is the text of the result line, or `null` for a pass.
- `report` is `null` when the game wrote no report. `log` is the game's log.
- `kind` is `crashed` also when the game's report cannot be used, for example when its `version` is not 1. The reason says so.

### JUnit

With `--junit <file>` the suite writes one `<testsuite name="drive-suite">`. Each script is a `<testcase name="<script>" classname="drive-suite" time="<seconds>">`. A failure has `<failure message="<reason>">` with the indented lines as text. A script that did not run has `<skipped/>`.

## The game's report

The suite reads the report that the game writes with `--drive-report`. It uses `verdict`, `failure`, `counts.checks`, `counts.screenshots`, and `screenshots`. Fields it does not know are ignored. The report must have `"version": 1`. Any other version stops that script with a message that names the version.

## GitHub Actions

```yaml
name: drive
on: [push, pull_request]
jobs:
  drive:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - name: Install a virtual display and a software GPU
        run: |
          sudo apt-get update
          sudo apt-get install -y xvfb mesa-vulkan-drivers libasound2-dev libudev-dev
      - name: Install drive-suite
        run: cargo install --git https://github.com/halfdeadgames/bevy_input_driver bevy_input_driver_suite
      - name: Build the game
        run: cargo build --release --features drive
      - name: Run the scripts
        run: >
          xvfb-run -a drive-suite tests/drive
          --game target/release/my_game
          --out tests/drive/out
          --junit tests/drive/out/junit.xml
      - name: Keep the results
        if: always()
        uses: actions/upload-artifact@v4
        with:
          name: drive-results
          path: tests/drive/out
```

`xvfb-run -a` gives the game a virtual display, and `mesa-vulkan-drivers` provides lavapipe, a software Vulkan driver, so the game can draw without a GPU. Software drawing can differ a little from a real GPU, so create the baselines on the same kind of machine that checks them, or raise `screenshot_tolerance`.
