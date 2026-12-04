//! Refuses script names that would send a results folder onto a path the suite writes itself.

use std::path::{Path, PathBuf};

use crate::error::SuiteError;
use crate::paths;
use crate::resolve_path;
use crate::runner::REPORT_FILE_NAME;

/// Checks every script name before any script runs. A name must not end with a dot or a space
/// (Windows drops them, so `report.json.` would become `report.json`), must not hold a path
/// separator, and its results folder `<out>/<name>` must not be or contain the suite report
/// `<out>/report.json` or the JUnit file.
///
/// # Errors
///
/// Returns the first refused name, with the script file to rename.
pub fn check_script_names(
    folder: &Path,
    out: &Path,
    junit: Option<&Path>,
    names: &[String],
) -> Result<(), SuiteError> {
    let mut own_files = vec![(
        out.join(REPORT_FILE_NAME),
        format!("the suite's own {REPORT_FILE_NAME} in {}", paths::show(out)),
    )];
    if let Some(path) = junit {
        own_files.push((
            path.to_path_buf(),
            format!("the JUnit file {}", paths::show(path)),
        ));
    }
    for name in names {
        let rename = format!(
            "rename {}",
            paths::show(&folder.join(format!("{name}.drive")))
        );
        if name.ends_with(['.', ' ']) || name.contains(['/', '\\']) {
            return Err(SuiteError::new(format!(
                "the script name \"{name}\" is not allowed (it must not end with a dot or a \
                 space, and must not hold a path separator); {rename}"
            )));
        }
        let results = resolve_path(&out.join(name));
        for (file, description) in &own_files {
            if is_inside(&resolve_path(file), &results) {
                return Err(SuiteError::new(format!(
                    "the script name \"{name}\" clashes with {description}; {rename}"
                )));
            }
        }
    }
    Ok(())
}

/// True when `path` is `folder` or lies inside it. Windows paths compare without regard to case.
fn is_inside(path: &Path, folder: &Path) -> bool {
    if cfg!(windows) {
        let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        lower(path).starts_with(lower(folder))
    } else {
        path.starts_with(folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(out: &str, junit: Option<&str>, name: &str) -> Result<(), SuiteError> {
        check_script_names(
            Path::new("scripts"),
            Path::new(out),
            junit.map(Path::new),
            &[name.to_owned()],
        )
    }

    #[test]
    fn ordinary_names_pass() {
        assert!(check("out", Some("junit.xml"), "01_main_menu").is_ok());
        assert!(check("out", None, "report").is_ok());
    }

    #[test]
    fn a_name_that_is_the_suite_report_is_refused() {
        let problem = check("out", None, "report.json").expect_err("clash");
        let text = problem.to_string();
        assert!(
            text.contains("clashes with the suite's own report.json in out"),
            "{text}"
        );
        assert!(text.contains("rename scripts/report.json.drive"), "{text}");
    }

    #[test]
    fn dot_names_and_separators_are_refused() {
        for name in [".", "..", "...", "report.json.", "name ", "a/b", "a\\b"] {
            assert!(check("out", None, name).is_err(), "{name}");
        }
    }

    #[test]
    fn a_relative_out_and_an_absolute_junit_path_still_clash() {
        let junit = std::path::absolute("out/ci/junit.xml").expect("absolute path");
        let problem = check("out", junit.to_str(), "ci").expect_err("clash");
        assert!(problem.to_string().contains("JUnit file"), "{problem}");
        assert!(check("out", Some("./out/ci/junit.xml"), "ci").is_err());
    }

    #[test]
    fn a_results_folder_that_holds_the_junit_file_is_refused() {
        let problem = check("out", Some("out/ci/junit.xml"), "ci").expect_err("clash");
        assert!(problem.to_string().contains("JUnit file"), "{problem}");
        assert!(check("out", Some("out/ci.xml"), "ci").is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn windows_compares_names_without_regard_to_case() {
        assert!(check("out", None, "REPORT.JSON").is_err());
    }
}
