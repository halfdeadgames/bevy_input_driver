"""Tests for the pure functions in run_demo_scripts.py."""

import unittest

import run_demo_scripts as tool


class DeclaredOutputs(unittest.TestCase):
    def test_hash_and_slash_headers(self) -> None:
        lines = ["# expected output: first text  \n", "// Expected Output: second\n", "{}\n"]
        self.assertEqual(tool.declared_outputs(lines), ["first text", "second"])

    def test_ignored_after_header_lines(self) -> None:
        lines = ["# note\n"] * tool.HEADER_LINES + ["# expected output: late\n"]
        self.assertEqual(tool.declared_outputs(lines), [])

    def test_empty_text_is_ignored(self) -> None:
        self.assertEqual(tool.declared_outputs(["# expected output:   \n"]), [])


class FailVerdict(unittest.TestCase):
    def test_fail_with_line_number_passes(self) -> None:
        self.assertTrue(tool.has_fail_verdict("x\n[drive] FAIL a.drive (line 3)\n"))

    def test_pass_does_not_count(self) -> None:
        self.assertFalse(tool.has_fail_verdict("[drive] PASS a.drive\n"))

    def test_not_run_forms_do_not_count(self) -> None:
        self.assertFalse(tool.has_fail_verdict("[drive] FAIL a.drive: script not run\n"))
        self.assertFalse(tool.has_fail_verdict("[drive] FAIL: script not run\n"))

    def test_game_exited_form_counts(self) -> None:
        text = "[drive] FAIL a.drive: the game exited before the script finished (line 2)\n"
        self.assertTrue(tool.has_fail_verdict(text))

    def test_indented_counts_but_prefixed_does_not(self) -> None:
        self.assertTrue(tool.has_fail_verdict("   [drive] FAIL: x\n"))
        self.assertFalse(tool.has_fail_verdict("log: [drive] FAIL a.drive\n"))


class Judge(unittest.TestCase):
    def test_pass(self) -> None:
        self.assertEqual(tool.judge(0, 0, "", []), [])
        self.assertEqual(tool.judge(1, 1, "[drive] FAIL (line 1)\n", ["FAIL"]), [])

    def test_wrong_exit_code(self) -> None:
        self.assertEqual(
            tool.judge(0, 1, "", []), ["wrong exit code (expected 0, got 1)"]
        )

    def test_exit_one_without_verdict(self) -> None:
        self.assertEqual(tool.judge(1, 1, "parse error\n", []), ["no FAIL verdict line"])

    def test_other_expected_codes_need_no_verdict(self) -> None:
        self.assertEqual(tool.judge(2, 2, "nothing\n", []), [])

    def test_missing_output(self) -> None:
        self.assertEqual(tool.judge(0, 0, "abc", ["abc", "zzz"]), ['missing output "zzz"'])

    def test_several_reasons(self) -> None:
        reasons = tool.judge(1, 0, "", ["x"])
        self.assertEqual(len(reasons), 3)


if __name__ == "__main__":
    unittest.main()
