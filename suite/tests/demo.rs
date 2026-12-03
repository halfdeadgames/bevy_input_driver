//! Runs the built `drive-suite` against the `driver_demo` example. It needs a built example and a
//! machine that can create a window, so these tests are ignored by default.
//!
//! Run them by hand, with the path of the built example in `DRIVE_DEMO_BIN`:
//!
//! ```text
//! cargo build --example driver_demo
//! DRIVE_DEMO_BIN=<path to driver_demo> cargo test -p bevy_input_driver_suite --test demo -- --ignored
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const SUITE_BINARY: &str = env!("CARGO_BIN_EXE_drive-suite");

/// The path of the built demo, from `DRIVE_DEMO_BIN`.
fn demo_binary() -> PathBuf {
    let Ok(path) = std::env::var("DRIVE_DEMO_BIN") else {
        panic!("set DRIVE_DEMO_BIN to the path of the built driver_demo example");
    };
    PathBuf::from(path)
}

/// A fresh folder in the temp folder, removed when the test ends without a panic.
struct TestFolder(PathBuf);

impl TestFolder {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("drive_suite_test_{}_{label}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create the test folder");
        Self(path)
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create the target folder");
    for entry in fs::read_dir(from).expect("read the fixture folder") {
        let entry = entry.expect("read an entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy a fixture file");
        }
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(name)
}

fn run_suite(arguments: &[&std::ffi::OsStr]) -> Output {
    Command::new(SUITE_BINARY)
        .args(arguments)
        .output()
        .expect("start drive-suite")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
#[ignore = "needs the driver_demo binary named in DRIVE_DEMO_BIN and a window"]
fn passes_fails_and_compares_screenshots() {
    let game = demo_binary();
    let temp = TestFolder::new("compare");
    let suite_folder = temp.0.join("suite");
    copy_folder(&fixture("demo_suite"), &suite_folder);
    let out = temp.0.join("out");
    let junit = out.join("junit.xml");

    let run = |extra: &[&str], only: Option<&str>| {
        let mut arguments: Vec<&std::ffi::OsStr> = vec![
            suite_folder.as_os_str(),
            "--game".as_ref(),
            game.as_os_str(),
            "--out".as_ref(),
            out.as_os_str(),
            "--junit".as_ref(),
            junit.as_os_str(),
            "--tolerance".as_ref(),
            "0.05".as_ref(),
        ];
        arguments.extend(extra.iter().map(|argument| std::ffi::OsStr::new(*argument)));
        if let Some(name) = only {
            arguments.push("--only".as_ref());
            arguments.push(name.as_ref());
        }
        run_suite(&arguments)
    };

    // The first run makes the baseline. The other two scripts fail on their own, so exit 1.
    let first = run(&["--update-baselines"], None);
    let stdout = text(&first.stdout);
    assert_eq!(first.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("PASS  01_passes"), "{stdout}");
    assert!(stdout.contains("created baseline"), "{stdout}");
    assert!(stdout.contains("FAIL  02_check_fails"), "{stdout}");
    assert!(stdout.contains("FAIL  03_syntax_error"), "{stdout}");
    assert!(stdout.contains("script error"), "{stdout}");
    let baseline = suite_folder.join("01_passes").join("shot.png");
    assert!(baseline.is_file(), "{stdout}");

    // The second run compares against the baseline.
    let second = run(&[], None);
    let stdout = text(&second.stdout);
    assert_eq!(second.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("PASS  01_passes"), "{stdout}");
    assert!(stdout.contains("1 passed, 2 failed"), "{stdout}");
    assert!(stdout.contains("rerun: drive-suite"), "{stdout}");
    let suite_report = fs::read_to_string(out.join("report.json")).expect("suite report");
    let suite_report: serde_json::Value = serde_json::from_str(&suite_report).expect("json");
    assert_eq!(suite_report["version"], 1);
    assert_eq!(suite_report["passed"], 1);
    assert_eq!(suite_report["failed"], 2);
    assert_eq!(suite_report["scripts"][0]["kind"], "pass");
    assert_eq!(suite_report["scripts"][1]["kind"], "check_failed");
    assert_eq!(suite_report["scripts"][2]["kind"], "script_error");
    let junit_text = fs::read_to_string(&junit).expect("junit file");
    assert!(
        junit_text.contains("<testsuite name=\"drive-suite\""),
        "{junit_text}"
    );
    assert_eq!(junit_text.matches("<failure ").count(), 2, "{junit_text}");

    // The passing script alone exits 0.
    let alone = run(&[], Some("01_passes"));
    assert_eq!(alone.status.code(), Some(0), "{}", text(&alone.stdout));

    // Break the top half of the baseline so the script no longer matches.
    let mut image = image::open(&baseline)
        .expect("open the baseline")
        .to_rgba8();
    let half = image.height() / 2;
    for y in 0..half {
        for x in 0..image.width() {
            let pixel = image.get_pixel_mut(x, y);
            for channel in &mut pixel.0[..3] {
                *channel = if *channel < 128 { 255 } else { 0 };
            }
        }
    }
    image.save(&baseline).expect("save the changed baseline");
    let mismatch = run(&[], Some("01_passes"));
    let stdout = text(&mismatch.stdout);
    assert_eq!(mismatch.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("differs from baseline"), "{stdout}");
    assert!(
        out.join("01_passes").join("shot.diff.png").is_file(),
        "{stdout}"
    );
}

#[test]
#[ignore = "needs the driver_demo binary named in DRIVE_DEMO_BIN and a window"]
fn a_script_that_waits_forever_times_out_and_leaves_no_game_running() {
    // The demo is copied to a path only this test uses, so a game left running can be found
    // by that path.
    let temp = TestFolder::new("timeout");
    let extension = if cfg!(windows) { ".exe" } else { "" };
    let game = temp.0.join(format!("demo_copy{extension}"));
    fs::copy(demo_binary(), &game).expect("copy the demo");
    let suite_folder = temp.0.join("suite");
    copy_folder(&fixture("demo_timeout"), &suite_folder);

    let output = run_suite(&[
        suite_folder.as_os_str(),
        "--game".as_ref(),
        game.as_os_str(),
        "--timeout".as_ref(),
        "2".as_ref(),
    ]);
    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("FAIL  01_waits_forever"), "{stdout}");
    assert!(stdout.contains("timed out after 2s"), "{stdout}");
    // A slow first start can still be on line 3 when the timeout hits.
    assert!(
        stdout.contains("timed out after 2s at line 3: wait_until_drawn")
            || stdout.contains("timed out after 2s at line 4: wait_seconds 600"),
        "{stdout}"
    );
    assert_no_game_running(&game);
}

#[test]
#[ignore = "needs the driver_demo binary named in DRIVE_DEMO_BIN and a window"]
fn a_panicking_game_is_named_with_its_line_and_message() {
    let temp = TestFolder::new("panic");
    let game = demo_binary();
    let suite_folder = temp.0.join("suite");
    copy_folder(&fixture("demo_panic"), &suite_folder);

    let output = run_suite(&[
        suite_folder.as_os_str(),
        "--game".as_ref(),
        game.as_os_str(),
    ]);
    let stdout = text(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("FAIL  01_panics"), "{stdout}");
    assert!(
        stdout.contains("(panic) at line 4: expect demo_panic == true"),
        "{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.trim_start().starts_with("panic: ")),
        "{stdout}"
    );
}

/// On Windows a running program's file cannot be deleted, so deleting the copy proves that no
/// process runs it. Elsewhere `pgrep` looks for the path.
fn assert_no_game_running(game: &Path) {
    if cfg!(windows) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match fs::remove_file(game) {
                Ok(()) => return,
                Err(problem) => assert!(
                    Instant::now() < deadline,
                    "the game copy is still locked, so it may still run: {problem}"
                ),
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let Ok(found) = Command::new("pgrep").arg("-f").arg(game).status() else {
        eprintln!("pgrep is not available, so the check for a leftover game is skipped");
        return;
    };
    assert_eq!(
        found.code(),
        Some(1),
        "a game process still runs {}",
        game.display()
    );
}
