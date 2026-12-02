use std::fs;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn temporary_path(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is before the Unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("uvcheck-rs-{}-{nonce}-{name}", std::process::id()))
}

fn run_uvcheck(state_file: &Path, config_file: &Path, arguments: &[&str]) -> Output {
    run_uvcheck_with_environment(state_file, config_file, arguments, None)
}

fn run_uvcheck_with_quiet(
    state_file: &Path,
    config_file: &Path,
    arguments: &[&str],
    quiet: &str,
) -> Output {
    run_uvcheck_with_environment(state_file, config_file, arguments, Some(quiet))
}

fn run_uvcheck_with_environment(
    state_file: &Path,
    config_file: &Path,
    arguments: &[&str],
    quiet: Option<&str>,
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_uvcheck"));
    command
        .args(arguments)
        .env("UVCHECK_STATE_FILE", state_file)
        .env("UVCHECK_CONFIG_FILE", config_file)
        .env_remove("UVCHECK_QUIET")
        .env_remove("UVCHECK_PROGRESS");
    if let Some(value) = quiet {
        command.env("UVCHECK_QUIET", value);
    }
    command.output().expect("failed to run uvcheck")
}

#[test]
fn session_counts_commands_and_returns_failure() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");

    assert!(run_uvcheck(&state_file, &config_file, &["--start"])
        .status
        .success());
    assert!(
        run_uvcheck(&state_file, &config_file, &["python", "-c", "pass"])
            .status
            .success()
    );
    assert_eq!(
        run_uvcheck(
            &state_file,
            &config_file,
            &["python", "-c", "raise SystemExit(3)"],
        )
        .status
        .code(),
        Some(3),
    );

    let stopped = run_uvcheck(&state_file, &config_file, &["--stop"]);
    assert_eq!(stopped.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&stopped.stdout).contains("FAIL (1 PASS, 1 FAIL)"));
    assert!(!state_file.exists());
}

#[test]
fn no_arguments_runs_configured_commands() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    fs::write(
        &config_file,
        "#!/bin/bash\n\
         # Failed command\n\
         uv run python -c 'raise SystemExit(3)'\n\
         # Formatting\n\
         uv run python -c 'print(\"configured check\")'\n",
    )
    .expect("failed to write test configuration");

    let completed = run_uvcheck(&state_file, &config_file, &[]);
    let stdout = String::from_utf8_lossy(&completed.stdout);
    assert_eq!(completed.status.code(), Some(1));
    assert!(stdout.contains("configured check"));
    assert!(stdout.contains("FAIL Failed command check ("));
    assert!(stdout.contains("PASS Formatting check ("));
    assert!(stdout.contains("FAIL (1 PASS, 1 FAIL)"));
    assert!(!state_file.exists());

    fs::remove_file(config_file).expect("failed to remove test configuration");
}

#[test]
fn progress_reports_failures_and_continues() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    fs::write(
        &config_file,
        "# First\npython -c 'print(\"hidden\")'\n\
         # Broken\npython -c 'import sys; print(\"bad\"); print(\"error\", file=sys.stderr); sys.exit(3)'\n\
         # Last\npython -c 'pass'\n",
    )
    .unwrap();
    let result = run_uvcheck(&state_file, &config_file, &["--progress"]);
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1));
    assert!(stdout.contains("PASS [--------------------] First check\n"));
    assert!(stdout.contains("PASS [██████--------------] Broken check\n"));
    assert!(stdout.contains("FAIL [█████████████-------] Last check\n"));
    assert!(stdout.contains("FAIL [████████████████████] 2/3 passed in "));
    assert!(stdout.contains("+ uv run python -c"));
    assert!(stdout.contains("bad\n"));
    assert!(stderr.contains("error\n"));
    assert!(!stdout.contains("hidden\n"));
    assert!(!stdout.contains('\u{1b}'));
    assert!(!state_file.exists());
    fs::remove_file(config_file).unwrap();
}

#[test]
fn progress_single_empty_and_environment() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    let result = run_uvcheck(
        &state_file,
        &config_file,
        &["--progress", "python", "-c", "raise SystemExit(4)"],
    );
    assert_eq!(result.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&result.stdout)
        .contains("FAIL [████████████████████] 0/1 passed in "));
    fs::write(&config_file, "# empty\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_uvcheck"))
        .env("UVCHECK_STATE_FILE", &state_file)
        .env("UVCHECK_CONFIG_FILE", &config_file)
        .env("UVCHECK_PROGRESS", "")
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout)
        .starts_with("PASS [████████████████████] 0/0 passed in "));
    let result = Command::new(env!("CARGO_BIN_EXE_uvcheck"))
        .args(["--json", "python", "-c", "pass"])
        .env("UVCHECK_STATE_FILE", &state_file)
        .env("UVCHECK_PROGRESS", "")
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()["status"],
        "PASS"
    );
    for option in ["--json", "-x"] {
        let result = run_uvcheck(&state_file, &config_file, &["--progress", option]);
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains("--progress cannot be combined"));
    }
    fs::remove_file(config_file).unwrap();
}

#[test]
fn progress_terminal_colors_follow_aggregate_status() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    fs::write(
        &config_file,
        "# Broken\npython -c 'raise SystemExit(1)'\n# Next\npython -c 'pass'\n",
    )
    .unwrap();
    let (mut master, mut slave) = (-1, -1);
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let mut master = unsafe { fs::File::from_raw_fd(master) };
    let slave = unsafe { fs::File::from_raw_fd(slave) };
    let mut child = Command::new(env!("CARGO_BIN_EXE_uvcheck"))
        .arg("--progress")
        .env("UVCHECK_STATE_FILE", &state_file)
        .env("UVCHECK_CONFIG_FILE", &config_file)
        .env("TERM", "xterm")
        .env_remove("NO_COLOR")
        .stdout(slave)
        .spawn()
        .unwrap();
    let mut output = Vec::new();
    if let Err(error) = master.read_to_end(&mut output) {
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
    }
    assert_eq!(child.wait().unwrap().code(), Some(1));
    let output = String::from_utf8_lossy(&output);
    assert!(output.contains("\u{1b}[32m[--------------------]\u{1b}[0m Broken check"));
    assert!(output.contains("\u{1b}[31m[██████████----------]\u{1b}[0m Next check"));
    assert!(output.contains("\u{1b}[31m[████████████████████]\u{1b}[0m 1/2 passed"));
    fs::remove_file(config_file).unwrap();
}

#[test]
fn no_arguments_runs_shorthand_configured_commands_through_uv_run() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    fs::write(
        &config_file,
        "python -c 'print(\"shorthand configured check\")'\n",
    )
    .expect("failed to write test configuration");

    let completed = run_uvcheck(&state_file, &config_file, &[]);
    let stdout = String::from_utf8_lossy(&completed.stdout);
    assert!(completed.status.success());
    assert!(stdout.contains("+ uv run python -c"));
    assert!(stdout.contains("shorthand configured check"));
    assert!(stdout.contains("PASS python -c"));

    fs::remove_file(config_file).expect("failed to remove test configuration");
}

#[test]
fn direct_uvx_command_runs_as_written() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    let fake_bin = temporary_path("bin");
    fs::create_dir(&fake_bin).expect("failed to create fake binary directory");
    let fake_uvx = fake_bin.join("uvx");
    fs::write(&fake_uvx, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n")
        .expect("failed to write fake uvx executable");
    let mut permissions = fs::metadata(&fake_uvx)
        .expect("failed to inspect fake uvx executable")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&fake_uvx, permissions).expect("failed to make fake uvx executable");

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let completed = Command::new(env!("CARGO_BIN_EXE_uvcheck"))
        .args(["uvx", "basedpyright"])
        .env("UVCHECK_STATE_FILE", &state_file)
        .env("UVCHECK_CONFIG_FILE", &config_file)
        .env("PATH", path)
        .output()
        .expect("failed to run uvcheck");
    let stdout = String::from_utf8_lossy(&completed.stdout);

    assert!(completed.status.success());
    assert!(stdout.contains("+ uvx basedpyright"));
    assert!(stdout.contains("basedpyright\n"));

    fs::remove_dir_all(fake_bin).expect("failed to remove fake binary directory");
}

#[test]
fn direct_uv_run_command_does_not_add_another_uv_run() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    let fake_bin = temporary_path("bin");
    fs::create_dir(&fake_bin).expect("failed to create fake binary directory");
    let fake_uv = fake_bin.join("uv");
    fs::write(&fake_uv, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n")
        .expect("failed to write fake uv executable");
    let mut permissions = fs::metadata(&fake_uv)
        .expect("failed to inspect fake uv executable")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&fake_uv, permissions).expect("failed to make fake uv executable");

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let completed = Command::new(env!("CARGO_BIN_EXE_uvcheck"))
        .args(["uv", "run", "ruff", "check"])
        .env("UVCHECK_STATE_FILE", &state_file)
        .env("UVCHECK_CONFIG_FILE", &config_file)
        .env("PATH", path)
        .output()
        .expect("failed to run uvcheck");
    let stdout = String::from_utf8_lossy(&completed.stdout);

    assert!(completed.status.success());
    assert!(stdout.contains("+ uv run ruff check"));
    assert!(stdout.contains("run\nruff\ncheck\n"));

    fs::remove_dir_all(fake_bin).expect("failed to remove fake binary directory");
}

#[test]
fn json_command_report_captures_output_and_status() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");

    let completed = run_uvcheck(
        &state_file,
        &config_file,
        &[
            "--json",
            "python",
            "-c",
            "import sys; print('ok'); print('note', file=sys.stderr)",
        ],
    );
    let report: serde_json::Value = serde_json::from_slice(&completed.stdout).unwrap();

    assert!(completed.status.success());
    assert_eq!(report["status"], "PASS");
    assert_eq!(report["exit_code"], 0);
    assert_eq!(report["stdout"], "ok\n");
    assert_eq!(report["stderr"], "note\n");
}

#[test]
fn json_failed_command_preserves_exit_code() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");

    let completed = run_uvcheck(
        &state_file,
        &config_file,
        &["--json", "python", "-c", "raise SystemExit(3)"],
    );
    let report: serde_json::Value = serde_json::from_slice(&completed.stdout).unwrap();

    assert_eq!(completed.status.code(), Some(3));
    assert_eq!(report["status"], "FAIL");
    assert_eq!(report["exit_code"], 3);
}

#[test]
fn quiet_success_replaces_pending_status() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");

    let completed = run_uvcheck(
        &state_file,
        &config_file,
        &[
            "-q",
            "python",
            "-c",
            "import sys; print('hidden' + ' stdout'); print('hidden' + ' stderr', file=sys.stderr)",
        ],
    );
    let stdout = String::from_utf8_lossy(&completed.stdout);

    assert!(completed.status.success());
    assert!(stdout.starts_with("TODO python -c "));
    assert!(stdout.contains("\rPASS python -c "));
    assert!(stdout.ends_with("s)\n"));
    assert!(!stdout.contains("+ uv run"));
    assert!(!stdout.contains("hidden stdout"));
    assert!(completed.stderr.is_empty());
}

#[test]
fn quiet_progress_is_flushed_before_check_finishes() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    let code = "import time; time.sleep(1)";
    let pending = format!("TODO python -c '{code}'");
    let mut child = Command::new(env!("CARGO_BIN_EXE_uvcheck"))
        .args(["-q", "python", "-c", code])
        .env("UVCHECK_STATE_FILE", state_file)
        .env("UVCHECK_CONFIG_FILE", config_file)
        .env_remove("UVCHECK_QUIET")
        .env_remove("UVCHECK_PROGRESS")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut first = vec![0; pending.len()];
    stdout.read_exact(&mut first).unwrap();
    let still_running = child.try_wait().unwrap().is_none();
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).unwrap();
    let result = child.wait_with_output().unwrap();

    assert_eq!(first, pending.as_bytes());
    assert!(still_running);
    assert!(result.status.success());
    assert!(rest.starts_with("\rPASS python -c "));
    assert!(result.stderr.is_empty());
}

#[test]
fn quiet_json_has_no_progress_output() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    let result = run_uvcheck(
        &state_file,
        &config_file,
        &["-q", "--json", "python", "-c", "pass"],
    );
    assert!(result.status.success());
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["status"], "PASS");
}

#[test]
fn quiet_x_prints_command_but_keeps_output_hidden() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");

    let completed = run_uvcheck(
        &state_file,
        &config_file,
        &["-q", "-x", "python", "-c", "print('SUPPRESSED' + 'OUTPUT')"],
    );
    let stdout = String::from_utf8_lossy(&completed.stdout);

    assert!(completed.status.success());
    assert!(stdout.contains("+ uv run python -c"));
    assert!(stdout.contains("PASS python -c"));
    assert!(!stdout.contains("SUPPRESSEDOUTPUT"));
}

#[test]
fn quiet_failure_prints_command_and_output() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");

    let completed = run_uvcheck(
        &state_file,
        &config_file,
        &[
            "--quiet",
            "python",
            "-c",
            "import sys; print('failure stdout'); print('failure stderr', file=sys.stderr); raise SystemExit(4)",
        ],
    );
    let stdout = String::from_utf8_lossy(&completed.stdout);

    assert_eq!(completed.status.code(), Some(4));
    assert!(stdout.starts_with("TODO python -c "));
    assert!(stdout.contains("\r+ uv run python -c"));
    assert!(stdout.contains("+ uv run python -c"));
    assert!(stdout.contains("failure stdout"));
    assert!(String::from_utf8_lossy(&completed.stderr).contains("failure stderr"));
    assert!(stdout.contains("FAIL python -c "));
}

#[test]
fn quiet_terminal_clears_pending_before_failure_output() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    fs::write(&config_file, "# Broken\npython -c 'raise SystemExit(4)'\n").unwrap();
    let (mut master, mut slave) = (-1, -1);
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let mut master = unsafe { fs::File::from_raw_fd(master) };
    let slave = unsafe { fs::File::from_raw_fd(slave) };
    let mut child = Command::new(env!("CARGO_BIN_EXE_uvcheck"))
        .arg("-q")
        .env("UVCHECK_STATE_FILE", &state_file)
        .env("UVCHECK_CONFIG_FILE", &config_file)
        .env("TERM", "xterm")
        .env_remove("UVCHECK_PROGRESS")
        .stdout(slave)
        .spawn()
        .unwrap();
    let mut output = Vec::new();
    if let Err(error) = master.read_to_end(&mut output) {
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
    }
    assert_eq!(child.wait().unwrap().code(), Some(1));
    let output = String::from_utf8_lossy(&output);
    assert!(output.contains("TODO Broken check\r\u{1b}[2K+ uv run"));
    assert!(output.contains("FAIL"));
    fs::remove_file(config_file).unwrap();
}

#[test]
fn quiet_configured_success_hides_output_but_keeps_session_summary() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    fs::write(
        &config_file,
        "# Formatting\npython -c 'print(\"hidden configured output\")'\n",
    )
    .expect("failed to write test configuration");

    let completed = run_uvcheck(&state_file, &config_file, &["--quiet"]);
    let stdout = String::from_utf8_lossy(&completed.stdout);

    assert!(completed.status.success());
    assert!(stdout.starts_with("TODO Formatting check\rPASS Formatting check ("));
    assert!(stdout.contains("s)\n\nPASS (1 PASS, 0 FAIL) in "));
    assert!(!stdout.contains("hidden configured output"));

    fs::remove_file(config_file).expect("failed to remove test configuration");
}

#[test]
fn quiet_environment_variable_enables_quiet_mode() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    fs::write(
        &config_file,
        "# Environment default\npython -c 'print(\"hidden env output\")'\n",
    )
    .expect("failed to write test configuration");

    let completed = run_uvcheck_with_quiet(&state_file, &config_file, &[], "YES");
    let stdout = String::from_utf8_lossy(&completed.stdout);

    assert!(completed.status.success());
    assert!(stdout.contains("PASS Environment default check ("));
    assert!(stdout.contains("\n\nPASS (1 PASS, 0 FAIL) in "));
    assert!(!stdout.contains("hidden env output"));
    assert!(!stdout.contains("+ uv run"));

    fs::remove_file(config_file).expect("failed to remove test configuration");
}

#[test]
fn json_configured_report_includes_command_results_and_summary() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    fs::write(&config_file, "python -c 'print(\"configured\")'\n")
        .expect("failed to write test configuration");

    let completed = run_uvcheck(&state_file, &config_file, &["--json"]);
    let report: serde_json::Value = serde_json::from_slice(&completed.stdout).unwrap();

    assert!(completed.status.success());
    assert_eq!(report["commands"][0]["stdout"], "configured\n");
    assert_eq!(report["summary"]["status"], "PASS");
    assert_eq!(report["summary"]["passed"], 1);
    fs::remove_file(config_file).expect("failed to remove test configuration");
}

#[test]
fn junit_xml_configured_report_includes_logs_and_failures() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    let report_file = temporary_path("junit.xml");
    fs::write(
        &config_file,
        "python -c 'print(\"<configured>\")'\n\
         python -c 'import sys; print(\"bad & broken\", file=sys.stderr); raise SystemExit(3)'\n",
    )
    .expect("failed to write test configuration");

    let completed = run_uvcheck(
        &state_file,
        &config_file,
        &["--json", "--junit-xml", report_file.to_str().unwrap()],
    );
    let xml = fs::read_to_string(&report_file).expect("failed to read JUnit report");
    let mut reader = quick_xml::Reader::from_str(&xml);
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) => break,
            Ok(_) => {}
            Err(error) => panic!("invalid JUnit XML: {error}"),
        }
    }
    assert_eq!(completed.status.code(), Some(1));
    assert!(xml.contains("tests=\"2\""));
    assert!(xml.contains("failures=\"1\""));
    assert!(xml.contains("errors=\"0\""));
    let timestamps = xml
        .match_indices("timestamp=\"")
        .map(|(start, _)| {
            xml[start + "timestamp=\"".len()..]
                .split('\"')
                .next()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(timestamps.len(), 2);
    assert_eq!(timestamps[0], timestamps[1]);
    assert!(timestamps[0].ends_with('Z'));
    assert!(xml.contains("<system-out>&lt;configured&gt;"));
    assert!(xml.contains("<failure message=\"Command failed with exit code 3\">"));
    assert!(xml.contains("bad &amp; broken"));

    fs::remove_file(config_file).expect("failed to remove test configuration");
    fs::remove_file(report_file).expect("failed to remove JUnit report");
}

#[test]
fn junit_xml_single_command_writes_a_report_file() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    let report_file = temporary_path("single.xml");

    let completed = run_uvcheck(
        &state_file,
        &config_file,
        &[
            "--json",
            "--junit-xml",
            report_file.to_str().unwrap(),
            "python",
            "-c",
            "print('single')",
        ],
    );

    assert!(completed.status.success());
    let xml = fs::read_to_string(&report_file).expect("failed to read JUnit report");
    assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
    assert!(xml.contains("\n  <testsuite "));
    assert!(xml.contains("\n    <testcase "));
    assert!(xml.contains("tests=\"1\""));
    assert!(xml.contains("<system-out>single"));
    fs::remove_file(report_file).expect("failed to remove JUnit report");
}

#[test]
fn json_and_junit_xml_write_to_separate_outputs() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    let report_file = temporary_path("combined.xml");

    let completed = run_uvcheck(
        &state_file,
        &config_file,
        &[
            "--json",
            "--junit-xml",
            report_file.to_str().unwrap(),
            "python",
            "-c",
            "print('combined')",
        ],
    );

    let report: serde_json::Value = serde_json::from_slice(&completed.stdout).unwrap();
    assert!(completed.status.success());
    assert_eq!(report["stdout"], "combined\n");
    let xml = fs::read_to_string(&report_file).expect("failed to read JUnit report");
    assert!(xml.contains("errors=\"0\""));
    assert!(xml.contains("<system-out>combined"));
    fs::remove_file(report_file).expect("failed to remove JUnit report");
}

#[test]
fn junit_xml_requires_json_output_mode() {
    let state_file = temporary_path("state");
    let config_file = temporary_path("config");
    let report_file = temporary_path("junit.xml");

    let completed = run_uvcheck(
        &state_file,
        &config_file,
        &["--junit-xml", report_file.to_str().unwrap()],
    );

    assert_eq!(completed.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&completed.stderr).contains("--junit-xml requires --json"));
    assert!(!report_file.exists());
}
