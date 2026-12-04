//! `drive-suite`: runs every `.drive` script in a folder against a game, one at a time,
//! compares screenshots with baseline images, and prints one result line per script.
//!
//! Exit codes: 0 when every script passed, 1 when at least one failed, 2 when the suite could not
//! run at all.

mod cli;
mod compare;
mod config;
mod error;
mod game_report;
mod junit;
mod output;
mod paths;
mod result;
mod runner;
mod script_names;
mod suggest;
mod suite_report;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::Parser;

use crate::cli::Cli;
use crate::config::{Config, Window, validate_timeout, validate_tolerance};
use crate::error::SuiteError;
use crate::output::Layout;
use crate::result::{Outcome, ScriptResult};
use crate::runner::{RunSettings, run_script};

/// Every script passed.
const EXIT_PASSED: u8 = 0;
/// At least one script failed.
const EXIT_FAILED: u8 = 1;
/// The suite could not run.
const EXIT_COULD_NOT_RUN: u8 = 2;

/// The ending of a script's file name.
const SCRIPT_SUFFIX: &str = ".drive";

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run_suite(&cli) {
        Ok(code) => ExitCode::from(code),
        Err(problem) => {
            eprintln!("drive-suite: {problem}");
            ExitCode::from(EXIT_COULD_NOT_RUN)
        }
    }
}

/// The names (file names without `.drive`) of the scripts directly inside `folder`, sorted.
fn find_scripts(folder: &Path) -> Result<Vec<String>, SuiteError> {
    let read_problem = |problem: std::io::Error| {
        SuiteError::new(format!(
            "cannot read the folder {}: {problem}. Check the path and its permissions",
            paths::show(folder)
        ))
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(folder).map_err(read_problem)? {
        let entry = entry.map_err(read_problem)?;
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            if file_name.to_string_lossy().ends_with(SCRIPT_SUFFIX) {
                warn_skipped(&entry.path(), "its name is not valid UTF-8");
            }
            continue;
        };
        let Some(name) = file_name
            .strip_suffix(SCRIPT_SUFFIX)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        match fs::metadata(entry.path()) {
            Ok(metadata) if metadata.is_file() => names.push(name.to_owned()),
            Ok(_) => {}
            Err(problem) => warn_skipped(&entry.path(), &format!("cannot read it: {problem}")),
        }
    }
    names.sort();
    Ok(names)
}

fn warn_skipped(path: &Path, reason: &str) {
    eprintln!(
        "drive-suite: warning: skipped {}: {reason}",
        paths::show(path)
    );
}

/// Keeps the scripts named by `--only`, in folder order. No `--only` keeps them all.
fn select_scripts(
    scripts: &[String],
    only: &[String],
    folder: &Path,
) -> Result<Vec<String>, SuiteError> {
    if only.is_empty() {
        return Ok(scripts.to_vec());
    }
    for name in only {
        if !scripts.contains(name) {
            return Err(SuiteError::new(suggest::unknown_script_message(
                name,
                &paths::show(folder),
                scripts,
            )));
        }
    }
    Ok(scripts
        .iter()
        .filter(|name| only.contains(name))
        .cloned()
        .collect())
}

/// True when `game` is a file. On Windows a path without `.exe` also counts, because the
/// system adds it when it starts the program.
fn game_exists(game: &Path) -> bool {
    if game.is_file() {
        return true;
    }
    if cfg!(windows) {
        let mut with_extension = game.as_os_str().to_owned();
        with_extension.push(".exe");
        return PathBuf::from(with_extension).is_file();
    }
    false
}

/// The path to start the game with. On Unix a bare name such as `my_game` would be looked up in
/// `PATH`, so it becomes `./my_game`. A path with a folder part is used as typed.
fn launch_game_path(game: &Path) -> PathBuf {
    if !cfg!(windows) && game.is_relative() && game.components().count() == 1 {
        Path::new(".").join(game)
    } else {
        game.to_path_buf()
    }
}

/// An absolute path with links resolved as far as the path exists, so two spellings of one
/// place compare equal. The part that does not exist yet is added back unchanged.
pub(crate) fn resolve_path(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut existing = absolute.as_path();
    let mut missing: Vec<&OsStr> = Vec::new();
    loop {
        if let Ok(mut resolved) = fs::canonicalize(existing) {
            resolved.extend(missing.iter().rev());
            return resolved;
        }
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) => {
                missing.push(name);
                existing = parent;
            }
            _ => return absolute,
        }
    }
}

/// Refuses an out folder that would let the game or the suite touch the baselines: the scripts
/// folder itself, or any results folder `<out>/<name>` that is, contains, or lies inside a
/// baseline folder `<folder>/<name>`.
fn check_out_folder(folder: &Path, out: &Path, names: &[String]) -> Result<(), SuiteError> {
    let resolved_folder = resolve_path(folder);
    let resolved_out = resolve_path(out);
    if resolved_out == resolved_folder {
        return Err(SuiteError::new(format!(
            "--out {} is the scripts folder; the game would write over the baselines. Pick \
             another folder, such as {}",
            paths::show(out),
            paths::show(&folder.join("out"))
        )));
    }
    for name in names {
        let baseline = resolved_folder.join(name);
        let results = resolved_out.join(name);
        if results.starts_with(&baseline) || baseline.starts_with(&results) {
            return Err(SuiteError::new(format!(
                "the results folder {} overlaps the baseline folder {}; the game would write \
                 over the baselines. Pick another folder with --out",
                paths::show(&out.join(name)),
                paths::show(&folder.join(name))
            )));
        }
    }
    Ok(())
}

fn write_file(path: &Path, text: &str, what: &str) -> Result<(), SuiteError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|problem| {
            SuiteError::new(format!(
                "cannot create the folder {} for the {what}: {problem}",
                paths::show(parent)
            ))
        })?;
    }
    fs::write(path, text).map_err(|problem| {
        SuiteError::new(format!(
            "cannot write the {what} {}: {problem}. Check the path and its permissions",
            paths::show(path)
        ))
    })
}

fn run_suite(cli: &Cli) -> Result<u8, SuiteError> {
    if !cli.folder.is_dir() {
        return Err(SuiteError::new(format!(
            "the folder {} does not exist or is not a folder. Pass the folder that holds your \
             .drive scripts",
            paths::show(&cli.folder)
        )));
    }
    let scripts = find_scripts(&cli.folder)?;
    if scripts.is_empty() {
        return Err(SuiteError::new(format!(
            "there are no .drive scripts in {}. Put your scripts directly in that folder (it does \
             not look in subfolders)",
            paths::show(&cli.folder)
        )));
    }
    let config = Config::load(&cli.folder)?;
    let config_file = cli.folder.join(config::CONFIG_FILE_NAME);
    config.check_seed_names(&scripts, &paths::show(&config_file))?;
    let selected = select_scripts(&scripts, &cli.only, &cli.folder)?;
    let game = launch_game_path(&cli.game);
    if !game_exists(&game) {
        return Err(SuiteError::new(format!(
            "the game binary {} was not found. Build the game (for example `cargo build --release \
             --features drive`) and pass its path with --game",
            paths::show(&cli.game)
        )));
    }
    let timeout_seconds = cli.timeout.unwrap_or(config.timeout_seconds);
    validate_timeout(timeout_seconds, "--timeout or timeout_seconds")?;
    let tolerance = cli.tolerance.unwrap_or(config.screenshot_tolerance);
    validate_tolerance(tolerance, "--tolerance or screenshot_tolerance")?;
    let window = if cli.on_screen {
        Window::Onscreen
    } else {
        config.window
    };

    let out = cli.out_folder();
    check_out_folder(&cli.folder, &out, &selected)?;
    script_names::check_script_names(&cli.folder, &out, cli.junit.as_deref(), &selected)?;
    // Results from an earlier run must not survive a run that stops early.
    let _ = fs::remove_file(out.join("report.json"));
    if let Some(junit_path) = &cli.junit {
        let _ = fs::remove_file(junit_path);
    }
    let settings = RunSettings {
        game: &game,
        folder: &cli.folder,
        out: &out,
        window,
        timeout_seconds,
        tolerance,
        pixel_threshold: config.pixel_threshold,
        window_size: config.size,
        update_baselines: cli.update_baselines,
        extra_arguments: &cli.extra_arguments,
    };
    let entries: Vec<(String, u64)> = selected
        .iter()
        .map(|name| (name.clone(), config.seed_for(name)))
        .collect();
    let layout = Layout::new(&entries);

    let started = Instant::now();
    println!(
        "{}",
        output::header(entries.len(), &paths::show(&cli.folder), window.word())
    );
    let mut results: Vec<ScriptResult> = Vec::new();
    let mut stopped = false;
    let mut problem: Option<SuiteError> = None;
    for (name, seed) in &entries {
        if stopped {
            results.push(ScriptResult::not_run(name, *seed));
            continue;
        }
        let result = match run_script(&settings, name, *seed) {
            Ok(result) => result,
            Err(error) => {
                problem = Some(error);
                break;
            }
        };
        for line in output::result_lines(&result, &layout, &cli.rerun_command(name)) {
            println!("{line}");
        }
        stopped = cli.fail_fast && result.outcome == Outcome::Fail;
        results.push(result);
    }
    let total_seconds = started.elapsed().as_secs_f64();
    for line in output::summary_lines(&results, &layout, total_seconds) {
        println!("{line}");
    }

    // The summary is printed first. Both files are tried even when one fails, and the first
    // problem is the one reported.
    let written = suite_report::render(
        &paths::show(&cli.folder),
        &paths::show(&cli.game),
        &results,
        total_seconds,
    )
    .map_err(|reason| SuiteError::new(format!("cannot encode report.json: {reason}")))
    .and_then(|text| write_file(&out.join("report.json"), &text, "suite report"));
    if let Err(error) = written {
        problem.get_or_insert(error);
    }
    if let Some(junit_path) = &cli.junit {
        let text = junit::render(&results, total_seconds);
        if let Err(error) = write_file(junit_path, &text, "JUnit file") {
            problem.get_or_insert(error);
        }
    }
    if let Some(error) = problem {
        return Err(error);
    }

    let any_failed = results.iter().any(|result| result.outcome == Outcome::Fail);
    Ok(if any_failed { EXIT_FAILED } else { EXIT_PASSED })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scripts() -> Vec<String> {
        ["01_main_menu", "02_inventory", "03_save_load"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect()
    }

    #[test]
    fn only_keeps_folder_order_and_ignores_repeats() {
        let only = vec![
            "03_save_load".to_owned(),
            "01_main_menu".to_owned(),
            "01_main_menu".to_owned(),
        ];
        let selected = select_scripts(&scripts(), &only, Path::new("d")).expect("known names");
        assert_eq!(selected, ["01_main_menu", "03_save_load"]);
    }

    fn temp_folder(label: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("drive_suite_main_{}_{label}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create folder");
        path
    }

    #[test]
    fn out_equal_to_the_scripts_folder_is_refused() {
        let folder = temp_folder("same");
        let problem = check_out_folder(&folder, &folder, &scripts()).expect_err("same folder");
        let _ = fs::remove_dir_all(&folder);
        let text = problem.to_string();
        assert!(text.contains("is the scripts folder"), "{text}");
        assert!(text.contains("such as"), "{text}");
    }

    #[test]
    fn out_inside_a_baseline_folder_is_refused() {
        let folder = temp_folder("inside");
        let baseline = folder.join("02_inventory");
        fs::create_dir_all(&baseline).expect("create baseline folder");
        let out = baseline.join("results");
        let problem = check_out_folder(&folder, &out, &scripts()).expect_err("inside baseline");
        let _ = fs::remove_dir_all(&folder);
        assert!(problem.to_string().contains("overlaps"), "{problem}");
    }

    #[test]
    fn a_script_named_out_clashes_with_the_default_out_folder() {
        let folder = temp_folder("named_out");
        let names = vec!["out".to_owned()];
        let result = check_out_folder(&folder, &folder.join("out"), &names);
        let _ = fs::remove_dir_all(&folder);
        assert!(result.is_err());
    }

    #[test]
    fn a_separate_out_folder_is_fine() {
        let folder = temp_folder("fine");
        let result = check_out_folder(&folder, &folder.join("out"), &scripts());
        let sibling = check_out_folder(&folder, &folder.with_extension("results"), &scripts());
        let _ = fs::remove_dir_all(&folder);
        assert!(result.is_ok());
        assert!(sibling.is_ok());
    }

    #[test]
    fn a_bare_game_name_gets_a_current_folder_prefix_on_unix_only() {
        let bare = launch_game_path(Path::new("my_game"));
        if cfg!(windows) {
            assert_eq!(bare, PathBuf::from("my_game"));
        } else {
            assert_eq!(bare, Path::new(".").join("my_game"));
        }
        assert_eq!(
            launch_game_path(Path::new("target/release/my_game")),
            PathBuf::from("target/release/my_game")
        );
    }

    #[test]
    fn no_only_keeps_every_script() {
        let selected = select_scripts(&scripts(), &[], Path::new("d")).expect("all");
        assert_eq!(selected, scripts());
    }

    #[test]
    fn an_unknown_only_name_gets_a_hint() {
        let only = vec!["02_inventroy".to_owned()];
        let problem =
            select_scripts(&scripts(), &only, Path::new("tests/drive")).expect_err("unknown name");
        let text = problem.to_string();
        assert!(text.contains("\"02_inventroy\""), "{text}");
        assert!(text.contains("did you mean \"02_inventory\""), "{text}");
    }

    #[test]
    fn scripts_are_found_sorted_and_not_recursively() {
        let folder = std::env::temp_dir().join(format!("drive_suite_find_{}", std::process::id()));
        let nested = folder.join("nested");
        fs::create_dir_all(&nested).expect("create folders");
        for name in [
            "b.drive",
            "a.drive",
            "notes.txt",
            "c.drive.bak",
            "nested/d.drive",
        ] {
            fs::write(folder.join(name), b"").expect("write file");
        }
        let found = find_scripts(&folder);
        let _ = fs::remove_dir_all(&folder);
        assert_eq!(found.expect("readable folder"), ["a", "b"]);
    }

    #[test]
    fn a_folder_named_like_a_script_is_not_a_script() {
        let folder = temp_folder("dir_script");
        fs::create_dir_all(folder.join("odd.drive")).expect("create folder");
        let found = find_scripts(&folder);
        let _ = fs::remove_dir_all(&folder);
        assert!(found.expect("readable folder").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_script_is_found_and_a_broken_link_is_skipped() {
        let folder = temp_folder("links");
        let target = folder.join("real.txt");
        fs::write(&target, b"").expect("write file");
        std::os::unix::fs::symlink(&target, folder.join("linked.drive")).expect("link");
        std::os::unix::fs::symlink(folder.join("gone"), folder.join("broken.drive")).expect("link");
        let found = find_scripts(&folder);
        let _ = fs::remove_dir_all(&folder);
        assert_eq!(found.expect("readable folder"), ["linked"]);
    }
}
