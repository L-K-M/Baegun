use crate::errors::{BaegunError, Result};
use crate::models::ValidationResult;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const DEFAULT_EPUBCHECK_TIMEOUT_SECS: u64 = 120;
const MAX_HEAD_BYTES: usize = 240 * 1024;
const MAX_TAIL_BYTES: usize = 16 * 1024;

pub fn run_epubcheck(
    epubcheck_bin: &str,
    epub_path: &Path,
    fail_on_warn: bool,
    timeout: Duration,
) -> Result<ValidationResult> {
    let mut command = Command::new(epubcheck_bin);
    command
        .arg(epub_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    let mut child = command.spawn().map_err(|error| {
        BaegunError::validation(format!(
            "Failed launching epubcheck binary '{}': {error}",
            epubcheck_bin
        ))
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = thread::spawn(move || read_bounded(stdout_pipe));
    let stderr_reader = thread::spawn(move || read_bounded(stderr_pipe));

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    terminate_process_tree(&mut child);
                    let _ = child.wait();
                    let stdout = stdout_reader.join().unwrap_or_default();
                    let stderr = stderr_reader.join().unwrap_or_default();
                    let raw_output = combine_output(&stdout, &stderr);
                    let mut message = format!(
                        "epubcheck timed out after {} second(s) and was stopped",
                        timeout.as_secs()
                    );
                    if !raw_output.trim().is_empty() {
                        message.push_str(&format!("\n{raw_output}"));
                    }
                    return Err(BaegunError::validation(message));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                terminate_process_tree(&mut child);
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(BaegunError::validation(format!(
                    "Failed waiting for epubcheck binary '{}': {error}",
                    epubcheck_bin
                )));
            }
        }
    };

    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    let raw_output = combine_output(&stdout, &stderr);
    let counts = parse_diagnostic_counts(&raw_output);

    let warnings = counts.warnings;
    let errors = counts.errors;
    let passed = status.success() && errors == 0 && !(fail_on_warn && warnings > 0);

    let result = ValidationResult {
        warnings,
        errors,
        passed,
        raw_output: raw_output.clone(),
    };

    if !passed {
        let mut message = if status.success() {
            format!(
                "epubcheck reported validation issues (errors: {}, warnings: {})",
                errors, warnings
            )
        } else {
            format!(
                "epubcheck failed ({}) with validation issues (errors: {}, warnings: {})",
                status_display(&status),
                errors,
                warnings
            )
        };
        if fail_on_warn && warnings > 0 && errors == 0 {
            message.push_str("; fail-on-warn is enabled");
        }
        if !raw_output.trim().is_empty() {
            message.push_str(&format!("\n{raw_output}"));
        }
        return Err(BaegunError::validation(message));
    }

    Ok(result)
}

fn status_display(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "terminated by signal".to_string(),
    }
}

#[derive(Debug, Default)]
struct BoundedOutput {
    head: Vec<u8>,
    tail: Vec<u8>,
    truncated: bool,
}

impl BoundedOutput {
    fn push_tail(&mut self, bytes: &[u8]) {
        self.tail.extend_from_slice(bytes);
        if self.tail.len() > MAX_TAIL_BYTES {
            let overflow = self.tail.len() - MAX_TAIL_BYTES;
            self.tail.drain(..overflow);
        }
    }
}

fn read_bounded<R: Read>(reader: Option<R>) -> BoundedOutput {
    let Some(mut reader) = reader else {
        return BoundedOutput::default();
    };
    let mut output = BoundedOutput::default();
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if output.head.len() < MAX_HEAD_BYTES {
                    let remaining = MAX_HEAD_BYTES - output.head.len();
                    let keep = read.min(remaining);
                    output.head.extend_from_slice(&buffer[..keep]);
                    if keep < read {
                        output.truncated = true;
                        output.push_tail(&buffer[keep..read]);
                    }
                } else {
                    output.truncated = true;
                    output.push_tail(&buffer[..read]);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    output
}

fn append_bounded(raw: &mut String, stream: &BoundedOutput) {
    if stream.head.is_empty() && stream.tail.is_empty() {
        return;
    }
    if !raw.is_empty() && !raw.ends_with('\n') {
        raw.push('\n');
    }
    raw.push_str(&String::from_utf8_lossy(&stream.head));
    if stream.truncated {
        if !raw.is_empty() && !raw.ends_with('\n') {
            raw.push('\n');
        }
        raw.push_str("[epubcheck output truncated]\n");
        raw.push_str(&String::from_utf8_lossy(&stream.tail));
    }
}

fn combine_output(stdout: &BoundedOutput, stderr: &BoundedOutput) -> String {
    let mut raw = String::new();
    append_bounded(&mut raw, stdout);
    append_bounded(&mut raw, stderr);
    raw
}

fn terminate_process_tree(child: &mut Child) {
    let pid = child.id();

    #[cfg(unix)]
    {
        const SIGKILL: i32 = 9;
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        if let Ok(group) = i32::try_from(pid) {
            // The child starts its own process group, so -pid reaches wrappers
            // and any Java/helper children they launched.
            unsafe {
                kill(-group, SIGKILL);
            }
        }
    }

    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    let _ = child.kill();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiagnosticCounts {
    errors: usize,
    warnings: usize,
}

fn parse_diagnostic_counts(raw_output: &str) -> DiagnosticCounts {
    if let Some(counts) = parse_summary_line(raw_output) {
        return counts;
    }

    let mut counts = DiagnosticCounts {
        errors: 0,
        warnings: 0,
    };
    for line in raw_output.lines() {
        if line.starts_with("ERROR(") || line.starts_with("FATAL(") || line.starts_with("ERROR:") {
            counts.errors += 1;
        } else if line.starts_with("WARNING(") || line.starts_with("WARNING:") {
            counts.warnings += 1;
        }
    }
    counts
}

fn parse_summary_line(raw_output: &str) -> Option<DiagnosticCounts> {
    for line in raw_output.lines().rev() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Messages:") else {
            continue;
        };
        let mut counts = DiagnosticCounts {
            errors: 0,
            warnings: 0,
        };
        let mut recognized = false;
        for part in rest.split(['/', ',']) {
            let mut fields = part.split_whitespace();
            let Some(value) = fields.next() else {
                continue;
            };
            let Ok(value) = value.parse::<usize>() else {
                continue;
            };
            let Some(label) = fields.next() else {
                continue;
            };
            let label = label.to_ascii_lowercase();
            if label.starts_with("fatal") || label.starts_with("error") {
                counts.errors += value;
                recognized = true;
            } else if label.starts_with("warning") {
                counts.warnings += value;
                recognized = true;
            } else if label.starts_with("info") {
                recognized = true;
            }
        }
        if recognized {
            return Some(counts);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{parse_diagnostic_counts, run_epubcheck, DiagnosticCounts};
    use crate::errors::ErrorKind;
    use std::fs;
    use std::time::{Duration, Instant};

    const REAL_CLEAN_OUTPUT: &str = "\
Validating using EPUB version 3.4 rules.
No errors or warnings detected.
Messages: 0 fatals / 0 errors / 0 warnings / 0 infos

EPUBCheck completed
";

    const REAL_FATAL_OUTPUT: &str = "\
Validating using EPUB version 3.4 rules.
FATAL(RSC-016): OEBPS/text/page-0001.xhtml(12,44): Fatal Error while parsing file: Attribute \"src\" was already specified for element \"img\".

Check finished with errors
Messages: 1 fatal / 0 errors / 0 warnings / 0 infos

EPUBCheck completed
";

    #[test]
    fn parses_real_epubcheck_clean_output() {
        assert_eq!(
            parse_diagnostic_counts(REAL_CLEAN_OUTPUT),
            DiagnosticCounts {
                errors: 0,
                warnings: 0
            }
        );
    }

    #[test]
    fn parses_real_epubcheck_fatal_output_as_an_error() {
        assert_eq!(
            parse_diagnostic_counts(REAL_FATAL_OUTPUT),
            DiagnosticCounts {
                errors: 1,
                warnings: 0
            }
        );
    }

    #[test]
    fn summary_counts_each_number_by_its_label() {
        let cases = [
            ("Messages: 0 fatals / 0 errors / 5 warnings / 0 infos", 0, 5),
            ("Messages: 1 fatal / 3 errors / 2 warnings / 0 infos", 4, 2),
            ("Messages: 0 fatals / 0 errors / 1 warning / 0 infos", 0, 1),
            ("Messages: 2 fatals / 1 error / 3 warnings / 4 infos", 3, 3),
        ];
        for (line, errors, warnings) in cases {
            assert_eq!(
                parse_diagnostic_counts(line),
                DiagnosticCounts { errors, warnings },
                "summary line: {line}"
            );
        }
    }

    #[test]
    fn diagnostic_counts_ignore_words_inside_messages() {
        let output = "\
WARNING(PKG-010): images/ERROR.png mentions ERROR and WARNING
WARNING(OPF-003): another warning
";
        assert_eq!(
            parse_diagnostic_counts(output),
            DiagnosticCounts {
                errors: 0,
                warnings: 2
            }
        );
    }

    #[cfg(unix)]
    fn write_script(directory: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = directory.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script should be written");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("script should be executable");
        path
    }

    #[cfg(unix)]
    #[test]
    fn counts_are_not_substring_matches() {
        let directory = tempfile::tempdir().expect("temp dir should be created");
        let script = write_script(
            directory.path(),
            "epubcheck",
            "printf 'Validating using EPUB version 3.4 rules.\\nWARNING(PKG-010): images/ERROR.png has WARNING in its name\\nMessages: 0 fatals / 0 errors / 1 warnings / 0 infos\\n\\nEPUBCheck completed\\n'\nexit 0",
        );
        let epub = directory.path().join("book.epub");
        fs::write(&epub, b"placeholder").expect("fixture should be written");

        let result = run_epubcheck(
            script.to_str().expect("script path is utf-8"),
            &epub,
            false,
            Duration::from_secs(5),
        )
        .expect("warning-only result should be returned");

        assert_eq!(result.errors, 0);
        assert_eq!(result.warnings, 1);
        assert!(result.passed);
    }

    #[cfg(unix)]
    #[test]
    fn warnings_fail_when_fail_on_warn_is_enabled() {
        let directory = tempfile::tempdir().expect("temp dir should be created");
        let script = write_script(
            directory.path(),
            "epubcheck",
            "printf 'Validating using EPUB version 3.4 rules.\\nWARNING(PKG-010): minor\\nMessages: 0 fatals / 0 errors / 1 warnings / 0 infos\\n\\nEPUBCheck completed\\n'\nexit 0",
        );
        let epub = directory.path().join("book.epub");
        fs::write(&epub, b"placeholder").expect("fixture should be written");

        let error = run_epubcheck(
            script.to_str().expect("script path is utf-8"),
            &epub,
            true,
            Duration::from_secs(5),
        )
        .expect_err("fail-on-warn should reject warnings");
        assert_eq!(error.kind, ErrorKind::Validation);
        assert!(error.message.contains("fail-on-warn"));
        assert!(error.message.contains("errors: 0, warnings: 1"));
    }

    #[cfg(unix)]
    #[test]
    fn hanging_epubcheck_is_stopped_at_the_timeout() {
        let directory = tempfile::tempdir().expect("temp dir should be created");
        let script = write_script(directory.path(), "epubcheck", "sleep 30\nexit 0");
        let epub = directory.path().join("book.epub");
        fs::write(&epub, b"placeholder").expect("fixture should be written");

        let started = Instant::now();
        let error = run_epubcheck(
            script.to_str().expect("script path is utf-8"),
            &epub,
            false,
            Duration::from_millis(250),
        )
        .expect_err("hanging validator should fail");
        let elapsed = started.elapsed();

        assert_eq!(error.kind, ErrorKind::Validation);
        assert!(error.message.contains("timed out"), "{}", error.message);
        assert!(
            elapsed < Duration::from_secs(5),
            "timeout should stop promptly, took {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn noisy_epubcheck_output_is_bounded() {
        let directory = tempfile::tempdir().expect("temp dir should be created");
        let script = write_script(
            directory.path(),
            "epubcheck",
            "head -c 1048576 /dev/zero | tr '\\0' x\nprintf '\\nMessages: 0 fatals / 0 errors / 5 warnings / 0 infos\\n'\nexit 0",
        );
        let epub = directory.path().join("book.epub");
        fs::write(&epub, b"placeholder").expect("fixture should be written");

        let result = run_epubcheck(
            script.to_str().expect("script path is utf-8"),
            &epub,
            false,
            Duration::from_secs(10),
        )
        .expect("noisy but successful run should return");

        assert!(result.raw_output.contains("truncated"));
        assert!(
            result.raw_output.len() < 300 * 1024,
            "raw output should be capped, got {}",
            result.raw_output.len()
        );
        assert_eq!(result.errors, 0);
        assert_eq!(
            result.warnings, 5,
            "trailing summary must survive truncation"
        );
        assert!(result
            .raw_output
            .contains("Messages: 0 fatals / 0 errors / 5 warnings / 0 infos"));
    }

    #[cfg(unix)]
    #[test]
    fn fail_on_warn_rejects_real_five_warning_summary() {
        let directory = tempfile::tempdir().expect("temp dir should be created");
        let script = write_script(
            directory.path(),
            "epubcheck",
            "printf 'Validating using EPUB version 3.4 rules.\\nMessages: 0 fatals / 0 errors / 5 warnings / 0 infos\\n\\nEPUBCheck completed\\n'\nexit 0",
        );
        let epub = directory.path().join("book.epub");
        fs::write(&epub, b"placeholder").expect("fixture should be written");

        let error = run_epubcheck(
            script.to_str().expect("script path is utf-8"),
            &epub,
            true,
            Duration::from_secs(5),
        )
        .expect_err("five warnings with fail-on-warn must fail");
        assert_eq!(error.kind, ErrorKind::Validation);
        assert!(error.message.contains("fail-on-warn"), "{}", error.message);
        assert!(
            error.message.contains("errors: 0, warnings: 5"),
            "{}",
            error.message
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_zero_exit_without_diagnostics_fails_with_clear_message() {
        let directory = tempfile::tempdir().expect("temp dir should be created");
        let script = write_script(directory.path(), "epubcheck", "exit 7");
        let epub = directory.path().join("book.epub");
        fs::write(&epub, b"placeholder").expect("fixture should be written");

        let error = run_epubcheck(
            script.to_str().expect("script path is utf-8"),
            &epub,
            false,
            Duration::from_secs(5),
        )
        .expect_err("non-zero exit should fail");
        assert_eq!(error.kind, ErrorKind::Validation);
        assert!(error.message.contains("exit code 7"), "{}", error.message);
    }

    #[test]
    fn missing_validator_returns_validation_error() {
        let directory = tempfile::tempdir().expect("temp dir should be created");
        let epub = directory.path().join("book.epub");
        fs::write(&epub, b"placeholder").expect("fixture should be written");

        let error = run_epubcheck(
            "definitely-not-a-real-epubcheck-binary-xyz",
            &epub,
            false,
            Duration::from_secs(5),
        )
        .expect_err("missing binary should fail");
        assert_eq!(error.kind, ErrorKind::Validation);
        assert!(error.message.contains("Failed launching"));
    }
}
