"""Tests for the uvcheck command-line interface."""

from __future__ import annotations

import errno
import json
import os
import pty
import subprocess
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

import uvcheck

UVCHECK = Path(__file__).parent / "uvcheck"


class UvcheckTest(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary_directory = tempfile.TemporaryDirectory()
        self.state_file = Path(self.temporary_directory.name) / "state"
        self.config_file = Path(self.temporary_directory.name) / ".uvcheck"
        self.environment = os.environ | {
            "UVCHECK_CONFIG_FILE": str(self.config_file),
            "UVCHECK_STATE_FILE": str(self.state_file),
        }
        self.environment.pop("UVCHECK_QUIET", None)
        self.environment.pop("UVCHECK_PROGRESS", None)

    def tearDown(self) -> None:
        self.temporary_directory.cleanup()

    def run_uvcheck(self, *arguments: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [UVCHECK, *arguments],
            check=False,
            capture_output=True,
            env=self.environment,
            text=True,
        )

    def test_session_counts_commands_and_returns_failure(self) -> None:
        self.assertEqual(self.run_uvcheck("--start").returncode, 0)
        self.assertRegex(self.state_file.read_text(encoding="utf-8"), r"^\d+ 0 0\n$")
        self.assertEqual(self.run_uvcheck("python", "-c", "pass").returncode, 0)
        self.assertEqual(self.run_uvcheck("python", "-c", "raise SystemExit(3)").returncode, 3)

        stopped = self.run_uvcheck("--stop")

        self.assertEqual(stopped.returncode, 1)
        self.assertRegex(stopped.stdout, r"FAIL \(1 PASS, 1 FAIL\) in \d+\.\d{2}s")
        self.assertFalse(self.state_file.exists())

    def test_stop_without_active_session_returns_usage_error(self) -> None:
        stopped = self.run_uvcheck("--stop")

        self.assertEqual(stopped.returncode, 2)
        self.assertEqual(stopped.stderr, "uvcheck: no active session\n")

    def test_json_command_report_captures_output_and_status(self) -> None:
        result = self.run_uvcheck(
            "--json",
            "python",
            "-c",
            "import sys; print('ok'); print('note', file=sys.stderr)",
        )

        self.assertEqual(result.returncode, 0)
        report = json.loads(result.stdout)
        self.assertEqual(report["status"], "PASS")
        self.assertEqual(report["exit_code"], 0)
        self.assertEqual(report["stdout"], "ok\n")
        self.assertEqual(report["stderr"], "note\n")

    def test_json_failed_command_preserves_exit_code(self) -> None:
        result = self.run_uvcheck("--json", "python", "-c", "raise SystemExit(3)")

        self.assertEqual(result.returncode, 3)
        report = json.loads(result.stdout)
        self.assertEqual(report["status"], "FAIL")
        self.assertEqual(report["exit_code"], 3)

    def test_quiet_success_replaces_pending_status(self) -> None:
        result = self.run_uvcheck(
            "-q",
            "python",
            "-c",
            "import sys; print('hidden' + ' stdout'); print('hidden' + ' stderr', file=sys.stderr)",
        )

        self.assertEqual(result.returncode, 0)
        self.assertRegex(result.stdout, r"^TODO python -c .*\nPASS python -c .* \(\d+\.\d{2}s\)\n$")
        self.assertEqual(result.stderr, "")
        self.assertNotIn("+ uv run", result.stdout)
        self.assertNotIn("hidden stdout", result.stdout)

    def test_quiet_progress_is_flushed_before_check_finishes(self) -> None:
        command = ["python", "-c", "import time; time.sleep(1)"]
        pending = f"TODO {' '.join(command)}".encode()
        process = subprocess.Popen(
            [UVCHECK, "-q", *command],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=self.environment,
        )
        try:
            assert process.stdout is not None
            self.assertEqual(process.stdout.read(len(pending)), pending)
            self.assertIsNone(process.poll())
        finally:
            stdout, stderr = process.communicate(timeout=10)
        self.assertEqual(process.returncode, 0)
        self.assertRegex(stdout, rb"^\rPASS python -c .* \(\d+\.\d{2}s\)\n$")
        self.assertEqual(stderr, b"")

    def test_quiet_json_has_no_progress_output(self) -> None:
        result = self.run_uvcheck("-q", "--json", "python", "-c", "pass")
        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout)["status"], "PASS")

    def test_quiet_x_prints_command_but_keeps_output_hidden(self) -> None:
        result = self.run_uvcheck(
            "-q",
            "-x",
            "python",
            "-c",
            "print('SUPPRESSED' + 'OUTPUT')",
        )

        self.assertEqual(result.returncode, 0)
        self.assertIn("+ uv run python -c", result.stdout)
        self.assertIn("PASS python -c", result.stdout)
        self.assertNotIn("SUPPRESSEDOUTPUT", result.stdout)

    def test_quiet_failure_prints_command_and_output(self) -> None:
        result = self.run_uvcheck(
            "--quiet",
            "python",
            "-c",
            "import sys; print('failure stdout'); print('failure stderr', file=sys.stderr); raise SystemExit(4)",
        )

        self.assertEqual(result.returncode, 4)
        self.assertIn("TODO python -c", result.stdout)
        self.assertIn("+ uv run python -c", result.stdout)
        self.assertIn("failure stdout", result.stdout)
        self.assertIn("failure stderr", result.stderr)
        self.assertRegex(result.stdout, r"FAIL python -c .* \(\d+\.\d{2}s\)")

    def test_quiet_terminal_clears_pending_before_failure_output(self) -> None:
        self.config_file.write_text("# Broken\npython -c 'raise SystemExit(4)'\n", encoding="utf-8")
        self.environment["TERM"] = "xterm"
        master, slave = pty.openpty()
        try:
            process = subprocess.Popen([UVCHECK, "-q"], stdout=slave, stderr=subprocess.PIPE, env=self.environment)
            os.close(slave)
            slave = -1
            chunks = []
            while True:
                try:
                    chunk = os.read(master, 4096)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    break
                if not chunk:
                    break
                chunks.append(chunk)
            _, stderr = process.communicate()
        finally:
            os.close(master)
            if slave != -1:
                os.close(slave)
        output = b"".join(chunks)
        self.assertEqual(process.returncode, 1, stderr)
        self.assertIn(b"TODO Broken check\r\x1b[2K+ uv run", output)
        self.assertIn(b"FAIL", output)

    def test_progress_configured_reports_failures_and_continues(self) -> None:
        self.config_file.write_text(
            "# First\npython -c 'print(\"hidden\")'\n"
            '# Broken\npython -c \'import sys; print("bad"); print("error", file=sys.stderr); sys.exit(3)\'\n'
            "# Last\npython -c 'pass'\n",
            encoding="utf-8",
        )

        result = self.run_uvcheck("--progress")

        self.assertEqual(result.returncode, 1)
        self.assertIn("PASS [--------------------] First check\n", result.stdout)
        self.assertIn("PASS [██████--------------] Broken check\n", result.stdout)
        self.assertIn("FAIL [█████████████-------] Last check\n", result.stdout)
        self.assertRegex(result.stdout, r"FAIL \[████████████████████\] 2/3 passed in \d+\.\d{2}s\n$")
        self.assertIn("+ uv run python -c", result.stdout)
        self.assertIn("bad\n", result.stdout)
        self.assertIn("error\n", result.stderr)
        self.assertNotIn("hidden\n", result.stdout)
        self.assertNotIn("\033", result.stdout)
        self.assertFalse(self.state_file.exists())

    def test_progress_single_and_empty_checks(self) -> None:
        result = self.run_uvcheck("--progress", "python", "-c", "raise SystemExit(4)")
        self.assertEqual(result.returncode, 4)
        self.assertRegex(result.stdout, r"FAIL \[████████████████████\] 0/1 passed in \d+\.\d{2}s\n$")
        self.config_file.write_text("# empty\n", encoding="utf-8")
        result = self.run_uvcheck("--progress")
        self.assertEqual(result.returncode, 0)
        self.assertRegex(result.stdout, r"^PASS \[████████████████████\] 0/0 passed in \d+\.\d{2}s\n$")

    def test_progress_rejects_incompatible_modes(self) -> None:
        for option in ("--json", "-x"):
            with self.subTest(option=option):
                result = self.run_uvcheck("--progress", option)
                self.assertEqual(result.returncode, 2)
                self.assertIn("--progress cannot be combined", result.stderr)

    def test_progress_environment_enables_mode_but_json_overrides_it(self) -> None:
        self.environment["UVCHECK_PROGRESS"] = ""
        result = self.run_uvcheck("python", "-c", "pass")
        self.assertEqual(result.returncode, 0)
        self.assertRegex(result.stdout, r"PASS \[████████████████████\] 1/1 passed in \d+\.\d{2}s\n$")
        result = self.run_uvcheck("--json", "python", "-c", "pass")
        self.assertEqual(json.loads(result.stdout)["status"], "PASS")

    def test_progress_terminal_colors_follow_aggregate_status(self) -> None:
        self.config_file.write_text(
            "# Broken\npython -c 'raise SystemExit(1)'\n# Next\npython -c 'pass'\n",
            encoding="utf-8",
        )
        self.environment["TERM"] = "xterm"
        self.environment.pop("NO_COLOR", None)
        master, slave = pty.openpty()
        try:
            process = subprocess.Popen(
                [UVCHECK, "--progress"],
                stdout=slave,
                stderr=subprocess.PIPE,
                env=self.environment,
            )
            os.close(slave)
            slave = -1
            chunks = []
            while True:
                try:
                    chunk = os.read(master, 4096)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    break
                if not chunk:
                    break
                chunks.append(chunk)
            _, stderr = process.communicate()
        finally:
            os.close(master)
            if slave != -1:
                os.close(slave)
        output = b"".join(chunks).decode("utf-8")
        self.assertEqual(process.returncode, 1, stderr)
        self.assertIn("\x1b[32m[--------------------]\x1b[0m Broken check", output)
        self.assertIn("\x1b[31m[██████████----------]\x1b[0m Next check", output)
        self.assertIn("\x1b[31m[████████████████████]\x1b[0m 1/2 passed", output)

    def test_direct_uvx_command_runs_as_written(self) -> None:
        fake_bin = self.config_file.parent / "bin"
        fake_bin.mkdir()
        fake_uvx = fake_bin / "uvx"
        fake_uvx.write_text("#!/bin/sh\nprintf '%s\\n' \"$@\"\n", encoding="utf-8")
        fake_uvx.chmod(0o755)
        self.environment["PATH"] = f"{fake_bin}{os.pathsep}{os.environ['PATH']}"

        result = self.run_uvcheck("uvx", "basedpyright")

        self.assertEqual(result.returncode, 0)
        self.assertIn("+ uvx basedpyright", result.stdout)
        self.assertIn("basedpyright\n", result.stdout)

    def test_direct_uv_run_command_does_not_add_another_uv_run(self) -> None:
        fake_bin = self.config_file.parent / "bin"
        fake_bin.mkdir()
        fake_uv = fake_bin / "uv"
        fake_uv.write_text("#!/bin/sh\nprintf '%s\\n' \"$@\"\n", encoding="utf-8")
        fake_uv.chmod(0o755)
        self.environment["PATH"] = f"{fake_bin}{os.pathsep}{os.environ['PATH']}"

        result = self.run_uvcheck("uv", "run", "ruff", "check")

        self.assertEqual(result.returncode, 0)
        self.assertIn("+ uv run ruff check", result.stdout)
        self.assertIn("run\nruff\ncheck\n", result.stdout)

    def test_json_configured_report_includes_command_results_and_summary(self) -> None:
        self.config_file.write_text("python -c 'print(\"configured\")'\n", encoding="utf-8")

        result = self.run_uvcheck("--json")

        self.assertEqual(result.returncode, 0)
        report = json.loads(result.stdout)
        self.assertEqual(report["commands"][0]["stdout"], "configured\n")
        self.assertEqual(report["summary"]["status"], "PASS")
        self.assertEqual(report["summary"]["passed"], 1)

    def test_xml_configured_report_includes_logs_and_failures(self) -> None:
        self.config_file.write_text(
            "python -c 'print(\"<configured>\")'\n"
            "python -c 'import sys; print(\"bad & broken\", file=sys.stderr); raise SystemExit(3)'\n",
            encoding="utf-8",
        )
        report_path = self.config_file.parent / "junit.xml"

        result = self.run_uvcheck("--json", "--junit-xml", str(report_path))

        report = ET.parse(report_path).getroot()
        self.assertEqual(result.returncode, 1)
        json_report = json.loads(result.stdout)
        self.assertEqual(json_report["summary"]["failed"], 1)
        self.assertEqual(report.attrib["tests"], "2")
        self.assertEqual(report.attrib["failures"], "1")
        self.assertEqual(report.attrib["errors"], "0")
        self.assertRegex(report.attrib["timestamp"], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
        testsuite = report.find("testsuite")
        assert testsuite is not None
        self.assertEqual(testsuite.attrib["errors"], "0")
        self.assertEqual(testsuite.attrib["timestamp"], report.attrib["timestamp"])
        cases = report.findall("./testsuite/testcase")
        self.assertEqual(cases[0].findtext("system-out"), "<configured>\n")
        failure = cases[1].find("failure")
        assert failure is not None
        self.assertEqual(failure.attrib["message"], "Command failed with exit code 3")
        self.assertEqual(cases[1].findtext("system-err"), "bad & broken\n")

    def test_xml_single_command_writes_a_junit_report(self) -> None:
        report_path = self.config_file.parent / "single.xml"

        result = self.run_uvcheck("--json", "--junit-xml", str(report_path), "python", "-c", "print('single')")

        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout)["stdout"], "single\n")
        xml = report_path.read_bytes()
        self.assertTrue(xml.startswith(b'<?xml version="1.0" encoding="UTF-8"?>\n'))
        self.assertIn(b"\n  <testsuite ", xml)
        self.assertIn(b"\n    <testcase ", xml)
        report = ET.parse(report_path).getroot()
        self.assertEqual(report.attrib["tests"], "1")
        testcase = report.find("./testsuite/testcase")
        assert testcase is not None
        self.assertEqual(
            testcase.attrib["name"],
            "uv run python -c 'print('\"'\"'single'\"'\"')'",
        )
        self.assertEqual(report.findtext("./testsuite/testcase/system-out"), "single\n")

    def test_xml_requires_a_report_path(self) -> None:
        result = self.run_uvcheck("--json", "--junit-xml")

        self.assertEqual(result.returncode, 2)
        self.assertIn("--junit-xml requires a PATH", result.stderr)

    def test_junit_xml_requires_json_output_mode(self) -> None:
        report_path = self.config_file.parent / "junit.xml"

        result = self.run_uvcheck("--junit-xml", str(report_path))

        self.assertEqual(result.returncode, 2)
        self.assertIn("--junit-xml requires --json", result.stderr)
        self.assertFalse(report_path.exists())

    def test_json_and_junit_xml_write_to_separate_outputs(self) -> None:
        report_path = self.config_file.parent / "combined.xml"
        result = self.run_uvcheck(
            "--json",
            "--junit-xml",
            str(report_path),
            "python",
            "-c",
            "print('combined')",
        )

        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout)["stdout"], "combined\n")
        self.assertEqual(
            ET.parse(report_path).getroot().findtext("./testsuite/testcase/system-out"),
            "combined\n",
        )

    def test_help_flags_print_usage_and_succeed(self) -> None:
        for flag in ("--help", "-h"):
            with self.subTest(flag=flag):
                result = self.run_uvcheck(flag)

                self.assertEqual(result.returncode, 0)
                self.assertIn("Usage:", result.stdout)
                self.assertIn("--quiet, -q", result.stdout)
                self.assertIn("--init", result.stdout)
                self.assertIn("--start", result.stdout)
                self.assertIn("--stop", result.stdout)
                self.assertIn("--junit-xml PATH", result.stdout)

    def test_status_colors_respect_tty_and_no_color(self) -> None:
        self.assertEqual(
            uvcheck.colorize_status("PASS", is_tty=True, no_color=False),
            "\033[32mPASS\033[0m",
        )
        self.assertEqual(
            uvcheck.colorize_status("FAIL", is_tty=True, no_color=False),
            "\033[31mFAIL\033[0m",
        )
        self.assertEqual(uvcheck.colorize_status("PASS", is_tty=False), "PASS")
        self.assertEqual(
            uvcheck.colorize_status("FAIL", is_tty=True, no_color=True),
            "FAIL",
        )

    def test_no_arguments_runs_configured_commands(self) -> None:
        self.config_file.write_text(
            "#!/bin/bash\n"
            "# Failed command\n"
            "uv run python -c 'raise SystemExit(3)'\n"
            "# Formatting\n"
            "uv run python -c 'print(\"configured check\")'\n",
            encoding="utf-8",
        )

        completed = self.run_uvcheck()

        self.assertEqual(completed.returncode, 1)
        self.assertIn("configured check", completed.stdout)
        self.assertIn("+ uv run python -c", completed.stdout)
        self.assertRegex(completed.stdout, r"FAIL Failed command check \(\d+\.\d{2}s\)")
        self.assertRegex(completed.stdout, r"PASS Formatting check \(\d+\.\d{2}s\)")
        self.assertRegex(completed.stdout, r"FAIL \(1 PASS, 1 FAIL\) in \d+\.\d{2}s")
        self.assertFalse(self.state_file.exists())

    def test_no_arguments_runs_shorthand_configured_commands_through_uv_run(self) -> None:
        self.config_file.write_text(
            "python -c 'print(\"shorthand configured check\")'\n",
            encoding="utf-8",
        )

        completed = self.run_uvcheck()

        self.assertEqual(completed.returncode, 0)
        self.assertIn("+ uv run python -c", completed.stdout)
        self.assertIn("shorthand configured check", completed.stdout)
        self.assertRegex(completed.stdout, r"PASS python -c .* \(\d+\.\d{2}s\)")

    def test_quiet_configured_success_hides_output_and_keeps_session_summary(self) -> None:
        self.config_file.write_text(
            "# Formatting\npython -c 'print(\"hidden configured output\")'\n",
            encoding="utf-8",
        )

        completed = self.run_uvcheck("--quiet")

        self.assertEqual(completed.returncode, 0)
        self.assertRegex(
            completed.stdout,
            r"^TODO Formatting check\nPASS Formatting check \(\d+\.\d{2}s\)\n\nPASS \(1 PASS, 0 FAIL\) in \d+\.\d{2}s\n$",
        )
        self.assertNotIn("hidden configured output", completed.stdout)

    def test_quiet_environment_variable_enables_quiet_mode(self) -> None:
        self.config_file.write_text(
            "# Environment default\npython -c 'print(\"hidden env output\")'\n",
            encoding="utf-8",
        )
        self.environment["UVCHECK_QUIET"] = " YES "

        completed = self.run_uvcheck()

        self.assertEqual(completed.returncode, 0)
        self.assertIn("PASS Environment default check (", completed.stdout)
        self.assertIn("\n\nPASS (1 PASS, 0 FAIL) in ", completed.stdout)
        self.assertNotIn("hidden env output", completed.stdout)
        self.assertNotIn("+ uv run", completed.stdout)

    def test_no_arguments_runs_uvx_and_uv_tool_commands(self) -> None:
        self.config_file.write_text(
            "uvx python -c 'print(\"uvx configured check\")'\n"
            "uv tool run python -c 'print(\"uv tool configured check\")'\n",
            encoding="utf-8",
        )

        completed = self.run_uvcheck()

        self.assertEqual(completed.returncode, 0)
        self.assertIn("+ uvx python -c", completed.stdout)
        self.assertIn("uvx configured check", completed.stdout)
        self.assertIn("+ uv tool run python -c", completed.stdout)
        self.assertIn("uv tool configured check", completed.stdout)


if __name__ == "__main__":
    unittest.main()
