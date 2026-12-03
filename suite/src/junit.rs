//! The JUnit XML file for CI systems that show test results.

use crate::result::{Outcome, ScriptResult, Tally};

/// Escapes text for an XML attribute or element. A character XML 1.0 cannot hold at all (a
/// control character such as the escape in a colored log line) is dropped.
pub fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' | '\n' | '\r' => escaped.push(character),
            other if other.is_control() || other == '\u{fffe}' || other == '\u{ffff}' => {}
            other => escaped.push(other),
        }
    }
    escaped
}

/// Escapes text for an XML attribute value. Like [`escape_xml`], but a tab or line break becomes
/// a character reference, because an XML parser turns a raw one in an attribute into a space.
pub fn escape_attribute(text: &str) -> String {
    escape_xml(text)
        .replace('\n', "&#10;")
        .replace('\r', "&#13;")
        .replace('\t', "&#9;")
}

/// The whole JUnit document: one `testsuite` named `drive-suite` with one `testcase` per script.
pub fn render(results: &[ScriptResult], total_seconds: f64) -> String {
    let tally = Tally::of(results);
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(&format!(
        "<testsuite name=\"drive-suite\" tests=\"{}\" failures=\"{}\" skipped=\"{}\" \
         time=\"{total_seconds:.3}\">\n",
        results.len(),
        tally.failed,
        tally.not_run,
    ));
    for result in results {
        let name = escape_attribute(&result.name);
        let time = result.duration_seconds;
        match result.outcome {
            Outcome::Pass => xml.push_str(&format!(
                "  <testcase name=\"{name}\" classname=\"drive-suite\" time=\"{time:.3}\"/>\n"
            )),
            Outcome::NotRun => xml.push_str(&format!(
                "  <testcase name=\"{name}\" classname=\"drive-suite\" time=\"{time:.3}\">\n    \
                 <skipped/>\n  </testcase>\n"
            )),
            Outcome::Fail => {
                let reason = escape_attribute(result.reason.as_deref().unwrap_or("failed"));
                let text = escape_xml(&result.details.join("\n"));
                xml.push_str(&format!(
                    "  <testcase name=\"{name}\" classname=\"drive-suite\" time=\"{time:.3}\">\n    \
                     <failure message=\"{reason}\">{text}</failure>\n  </testcase>\n"
                ));
            }
        }
    }
    xml.push_str("</testsuite>\n");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::Kind;

    #[test]
    fn noncharacters_are_dropped() {
        assert_eq!(escape_xml("a\u{fffe}b\u{ffff}c"), "abc");
    }

    #[test]
    fn attribute_values_keep_line_breaks_and_tabs_as_references() {
        assert_eq!(escape_attribute("a\nb\r\tc"), "a&#10;b&#13;&#9;c");
        assert_eq!(escape_xml("a\nb"), "a\nb");
    }

    #[test]
    fn the_five_special_characters_are_escaped() {
        assert_eq!(
            escape_xml("a & b < c > d \"e\" 'f'"),
            "a &amp; b &lt; c &gt; d &quot;e&quot; &apos;f&apos;"
        );
    }

    #[test]
    fn characters_xml_cannot_hold_are_dropped() {
        assert_eq!(escape_xml("a\u{1b}[31mb\tc\nd"), "a[31mb\tc\nd");
    }

    #[test]
    fn each_outcome_has_its_own_element() {
        let mut passed = ScriptResult::passed("01_a", 1);
        passed.duration_seconds = 1.5;
        let mut failed = ScriptResult::failed(
            "02_b",
            2,
            Kind::CheckFailed,
            "line 5: x < y & \"z\"".to_owned(),
            "check failed".to_owned(),
        );
        failed.details = vec![
            "log: out/02_b/game.log".to_owned(),
            "  last <line>".to_owned(),
        ];
        let skipped = ScriptResult::not_run("03_c", 3);
        let xml = render(&[passed, failed, skipped], 4.25);
        assert!(
            xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"),
            "{xml}"
        );
        assert!(
            xml.contains(
                "<testsuite name=\"drive-suite\" tests=\"3\" failures=\"1\" skipped=\"1\" \
                 time=\"4.250\">"
            ),
            "{xml}"
        );
        assert!(
            xml.contains("<testcase name=\"01_a\" classname=\"drive-suite\" time=\"1.500\"/>"),
            "{xml}"
        );
        assert!(
            xml.contains(
                "<failure message=\"line 5: x &lt; y &amp; &quot;z&quot;\">log: \
                 out/02_b/game.log\n  last &lt;line&gt;</failure>"
            ),
            "{xml}"
        );
        assert!(xml.contains("<skipped/>"), "{xml}");
        assert!(xml.ends_with("</testsuite>\n"), "{xml}");
    }
}
