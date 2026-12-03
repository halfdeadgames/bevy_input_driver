//! One way to show a path: with forward slashes on every platform, so console output, reports,
//! and JUnit files read the same on Windows, Linux, and macOS (Windows accepts both).

use std::path::Path;

/// Turns every backslash into a forward slash.
pub fn with_forward_slashes(text: &str) -> String {
    text.replace('\\', "/")
}

/// The path as text for display. On Windows backslashes become forward slashes; elsewhere a
/// backslash is a valid file name character and is left alone.
pub fn show(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        with_forward_slashes(&text)
    } else {
        text.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backslashes_become_forward_slashes() {
        assert_eq!(
            with_forward_slashes("tests\\drive/out\\a.png"),
            "tests/drive/out/a.png"
        );
    }

    #[test]
    fn a_joined_path_is_shown_with_forward_slashes_on_windows() {
        let path = Path::new("tests").join("drive").join("a.png");
        assert_eq!(show(&path), "tests/drive/a.png");
    }
}
