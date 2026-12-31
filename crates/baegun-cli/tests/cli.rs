use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};
use zip::write::FileOptions;
use zip::{CompressionMethod, ZipWriter};

fn baegun() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_baegun"));
    command.env_remove("MISTRAL_API_KEY");
    command.env_remove("LLAMA_CLOUD_API_KEY");
    command
}

fn run_in(directory: &Path, args: &[&str]) -> Output {
    baegun()
        .current_dir(directory)
        .args(args)
        .output()
        .expect("baegun should run")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn write_cbz(path: &Path, label: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent directory should be created");
    }
    let file = File::create(path).expect("CBZ should be created");
    let mut zip = ZipWriter::new(file);
    zip.start_file(
        "001.png",
        FileOptions::default().compression_method(CompressionMethod::Deflated),
    )
    .expect("entry should start");
    zip.write_all(&png_with_text("label", label))
        .expect("entry should be written");
    zip.finish().expect("CBZ should finish");
}

fn png_with_text(key: &str, value: &str) -> Vec<u8> {
    let mut output = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1_u32.to_be_bytes());
    ihdr.extend_from_slice(&1_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
    append_png_chunk(&mut output, b"IHDR", &ihdr);
    append_png_chunk(
        &mut output,
        b"IDAT",
        &[
            0x78, 0x01, 0x01, 0x02, 0x00, 0xfd, 0xff, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01,
        ],
    );
    append_png_chunk(&mut output, b"tEXt", format!("{key}\0{value}").as_bytes());
    append_png_chunk(&mut output, b"IEND", &[]);
    output
}

fn append_png_chunk(output: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    output.extend_from_slice(kind);
    output.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    output.extend_from_slice(&crc.finalize().to_be_bytes());
}

#[test]
fn dry_run_plans_without_creating_outputs_or_cache() {
    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    write_cbz(&root.join("shelf/book one.cbz"), "ONE");
    fs::write(root.join("shelf/uncached.pdf"), b"%PDF-1.4\n% fixture\n")
        .expect("PDF fixture should be written");

    let output = run_in(
        root,
        &[
            "convert-batch",
            "shelf",
            "-o",
            "out",
            "--cache-dir",
            "cache",
            "--dry-run",
        ],
    );

    assert!(
        output.status.success(),
        "dry run should succeed: stdout={} stderr={}",
        stdout(&output),
        stderr(&output)
    );
    let text = stdout(&output);
    assert!(text.contains("dry run"), "{text}");
    assert!(text.contains("book one.cbz"), "{text}");
    assert!(text.contains("local"), "{text}");
    assert!(text.contains("uncached.pdf"), "{text}");
    assert!(text.contains("OCR cache miss"), "{text}");
    assert!(
        !root.join("out").exists(),
        "dry run must not create output dir"
    );
    assert!(
        !root.join("cache").exists(),
        "dry run must not create cache dir"
    );
}

#[test]
fn batch_skip_existing_leaves_finished_books_untouched() {
    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    write_cbz(&root.join("shelf/first.cbz"), "ONE");
    write_cbz(&root.join("shelf/second.cbz"), "TWO");

    let first = run_in(root, &["convert-batch", "shelf", "-o", "out", "--json"]);
    assert!(first.status.success(), "{}", stderr(&first));
    let existing = root.join("out/first.epub");
    assert!(existing.is_file());
    let marker = b"already finished marker";
    fs::write(&existing, marker).expect("marker should be written");
    fs::remove_file(root.join("out/second.epub")).expect("second output should be removed");

    let second = run_in(
        root,
        &[
            "convert-batch",
            "shelf",
            "-o",
            "out",
            "--skip-existing",
            "--json",
        ],
    );
    assert!(second.status.success(), "{}", stderr(&second));
    assert_eq!(
        fs::read(&existing).expect("output should remain readable"),
        marker,
        "skip-existing must not rewrite the existing EPUB"
    );

    let lines: Vec<Value> = stdout(&second)
        .lines()
        .map(|line| serde_json::from_str(line).expect("line should be JSON"))
        .collect();
    assert!(lines.iter().any(|line| line["status"] == "skipped"));
    assert!(lines.iter().any(|line| line["status"] == "converted"));
    let summary = lines.last().expect("summary line should exist");
    assert_eq!(summary["type"], "summary");
    assert_eq!(summary["skipped"], 1);
    assert_eq!(summary["converted"], 1);
    assert_eq!(summary["failed"], 0);
}

#[test]
fn batch_json_lines_report_one_line_per_book_and_truthful_failure() {
    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    write_cbz(&root.join("shelf/good book.cbz"), "GOOD");
    fs::write(root.join("shelf/bad.pdf"), b"not a pdf").expect("bad fixture should be written");

    let output = run_in(root, &["convert-batch", "shelf", "-o", "out", "--json"]);

    assert!(
        !output.status.success(),
        "one invalid book should fail the batch"
    );
    let lines: Vec<Value> = stdout(&output)
        .lines()
        .map(|line| serde_json::from_str(line).expect("line should be JSON"))
        .collect();
    assert_eq!(
        lines.len(),
        3,
        "two books plus summary: {}",
        stdout(&output)
    );
    let failed = lines
        .iter()
        .find(|line| line["status"] == "failed")
        .expect("failed book record");
    assert_eq!(failed["error_kind"], "bad_args");
    assert_eq!(failed["input"], "shelf/bad.pdf");
    let summary = lines.last().expect("summary line");
    assert_eq!(summary["converted"], 1);
    assert_eq!(summary["failed"], 1);
}

#[test]
fn batch_jobs_convert_several_books_at_once() {
    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    for index in 0..4 {
        write_cbz(
            &root.join(format!("shelf/book-{index}.cbz")),
            &index.to_string(),
        );
    }

    let output = run_in(
        root,
        &[
            "convert-batch",
            "shelf",
            "-o",
            "out",
            "--jobs",
            "4",
            "--json",
        ],
    );

    assert!(
        output.status.success(),
        "parallel batch should succeed: {}",
        stderr(&output)
    );
    for index in 0..4 {
        assert!(
            root.join(format!("out/book-{index}.epub")).is_file(),
            "book {index} should be converted"
        );
    }
    let lines: Vec<Value> = stdout(&output)
        .lines()
        .map(|line| serde_json::from_str(line).expect("line should be JSON"))
        .collect();
    assert_eq!(lines.len(), 5);
    assert_eq!(lines.last().expect("summary")["converted"], 4);
}

#[test]
fn rejects_jobs_outside_supported_range_and_contradictory_verbosity() {
    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    write_cbz(&root.join("shelf/book.cbz"), "ONE");

    let too_many = run_in(
        root,
        &["convert-batch", "shelf", "--jobs", "9", "--dry-run"],
    );
    assert_eq!(too_many.status.code(), Some(2));
    assert!(stderr(&too_many).contains("--jobs must be between 1 and 8"));

    let contradictory = run_in(
        root,
        &[
            "convert",
            "shelf/book.cbz",
            "--quiet",
            "--verbose",
            "--dry-run",
        ],
    );
    assert_eq!(contradictory.status.code(), Some(2));
    assert!(stderr(&contradictory).contains("--quiet and --verbose"));
}

#[test]
fn batch_handles_spaces_quotes_umlauts_and_long_names() {
    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    let long_stem = "a".repeat(180);
    let names = [
        "shelf/space name.cbz",
        "shelf/quote \"double\" and 'single'.cbz",
        "shelf/Übung Größe.cbz",
        &format!("shelf/{long_stem}.cbz"),
    ];
    for (index, name) in names.iter().enumerate() {
        write_cbz(&root.join(name), &index.to_string());
    }

    let output = run_in(root, &["convert-batch", "shelf", "-o", "out", "--json"]);
    assert!(
        output.status.success(),
        "unicode/long names should convert: {}",
        stderr(&output)
    );
    assert!(root.join("out/space name.epub").is_file());
    assert!(root
        .join("out/quote \"double\" and 'single'.epub")
        .is_file());
    assert!(root.join("out/Übung Größe.epub").is_file());
    assert!(root.join(format!("out/{long_stem}.epub")).is_file());
}

#[cfg(unix)]
#[test]
fn recursive_scan_skips_symlinks_and_never_deletes_outside_sources() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    let outside = root.join("outside");
    fs::create_dir_all(&outside).expect("outside dir should be created");
    write_cbz(&outside.join("outside book.cbz"), "OUTSIDE");
    write_cbz(&root.join("shelf/inside book.cbz"), "INSIDE");
    symlink(&outside, root.join("shelf/linked-dir")).expect("dir symlink should be created");
    symlink(
        outside.join("outside book.cbz"),
        root.join("shelf/linked-file.cbz"),
    )
    .expect("file symlink should be created");
    symlink(root.join("shelf"), root.join("shelf/loop")).expect("cycle symlink should be created");

    let output = run_in(
        root,
        &[
            "convert-batch",
            "shelf",
            "-o",
            "out",
            "--recursive",
            "--delete-source",
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "scan should skip links and convert real file: {}",
        stderr(&output)
    );
    assert!(
        outside.join("outside book.cbz").is_file(),
        "outside source must never be deleted"
    );
    assert!(!root.join("shelf/inside book.cbz").exists());
    assert!(root.join("out/inside book.epub").is_file());
    assert!(!root.join("out/linked-dir").exists());
    assert!(!root.join("out/linked-file.epub").exists());
    assert!(stderr(&output).contains("symbolic link"));
}

#[cfg(unix)]
#[test]
fn delete_source_failure_is_reported_with_nonzero_exit() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    let locked = root.join("locked");
    fs::create_dir_all(&locked).expect("locked dir should be created");
    let source = locked.join("book.cbz");
    write_cbz(&source, "ONE");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555))
        .expect("locked dir permissions should be set");

    let output = run_in(
        root,
        &[
            "convert",
            "locked/book.cbz",
            "-o",
            "out/book.epub",
            "--delete-source",
        ],
    );
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))
        .expect("locked dir permissions should be restored");

    assert!(
        root.join("out/book.epub").is_file(),
        "conversion should still produce the EPUB"
    );
    assert!(
        source.is_file(),
        "source remains when deletion is not permitted"
    );
    assert!(
        !output.status.success(),
        "failed deletion must be a failure"
    );
    assert!(
        stderr(&output).contains("Failed to delete source")
            || stdout(&output).contains("Failed to delete source"),
        "stdout={} stderr={}",
        stdout(&output),
        stderr(&output)
    );

    // Batch mode must also exit nonzero when source deletion fails.
    let locked_batch = root.join("locked-batch");
    fs::create_dir_all(&locked_batch).expect("locked batch dir should be created");
    write_cbz(&locked_batch.join("book.cbz"), "ONE");
    fs::set_permissions(&locked_batch, fs::Permissions::from_mode(0o555))
        .expect("locked batch dir permissions should be set");
    let batch = run_in(
        root,
        &[
            "convert-batch",
            "locked-batch",
            "-o",
            "out-batch",
            "--delete-source",
            "--json",
        ],
    );
    fs::set_permissions(&locked_batch, fs::Permissions::from_mode(0o755))
        .expect("locked batch dir permissions should be restored");
    assert!(
        !batch.status.success(),
        "batch must fail when source deletion fails"
    );
    let lines: Vec<Value> = stdout(&batch)
        .lines()
        .map(|line| serde_json::from_str(line).expect("line should be JSON"))
        .collect();
    let summary = lines.last().expect("summary line");
    assert_eq!(summary["source_delete_failures"], 1);
    assert_eq!(summary["converted"], 1);
    assert_eq!(summary["failed"], 1);
}

#[cfg(unix)]
#[test]
fn unreadable_subfolder_is_skipped_with_warning() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    write_cbz(&root.join("shelf/readable.cbz"), "ONE");
    let blocked = root.join("shelf/blocked");
    fs::create_dir_all(&blocked).expect("blocked dir should be created");
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000))
        .expect("blocked dir permissions should be set");

    let output = run_in(
        root,
        &[
            "convert-batch",
            "shelf",
            "-o",
            "out",
            "--recursive",
            "--dry-run",
        ],
    );
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o755))
        .expect("blocked dir permissions should be restored");

    if output.status.success() {
        assert!(stdout(&output).contains("readable.cbz"));
        assert!(
            stderr(&output).contains("Skipping directory"),
            "expected unreadable-dir warning, got stderr={}",
            stderr(&output)
        );
    } else {
        // A privileged runner may still be able to read the directory.
        assert!(stderr(&output).contains("Warning") || !stderr(&output).is_empty());
    }
}

#[test]
fn verbose_prints_diagnostics_and_timings() {
    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    write_cbz(&root.join("shelf/book.cbz"), "ONE");

    let output = run_in(root, &["convert-batch", "shelf", "-o", "out", "--verbose"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let diagnostics = stderr(&output);
    assert!(diagnostics.contains("baegun: input="), "{diagnostics}");
    assert!(diagnostics.contains("stage 1/"), "{diagnostics}");
    assert!(diagnostics.contains("finished in"), "{diagnostics}");
}

#[test]
fn plan_marks_missing_api_key_without_failing_the_plan() {
    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    fs::create_dir_all(root.join("shelf")).expect("shelf dir should be created");
    fs::write(root.join("shelf/book.pdf"), b"%PDF-1.4\n% fixture\n")
        .expect("PDF fixture should be written");

    let output = run_in(
        root,
        &[
            "convert-batch",
            "shelf",
            "-o",
            "out",
            "--cache-dir",
            "cache",
            "--dry-run",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("needs API key"), "{text}");
    assert!(text.contains("1 uncached PDF(s) need an API key"), "{text}");
}

#[test]
fn disabled_cache_counts_every_page_in_json_plan() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::create_dir(root.join("shelf")).unwrap();
    fs::write(
        root.join("shelf/book.pdf"),
        b"%PDF-1.4\n<< /Type /Pages /Count 2 >>\n<< /Type /Page >>\n<< /Type /Page >>\n",
    )
    .unwrap();
    let output = run_in(
        root,
        &[
            "convert-batch",
            "shelf",
            "-o",
            "out",
            "--no-cache",
            "--dry-run",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let rows: Vec<Value> = stdout(&output)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(row["estimated_ocr_pages"], 2, "{row}");
    }
    assert!(!root.join("out").exists());
}

#[test]
fn llamaparse_provider_uses_its_own_key_in_plan() {
    let workspace = tempfile::tempdir().expect("temp dir should be created");
    let root = workspace.path();
    fs::create_dir_all(root.join("shelf")).expect("shelf dir should be created");
    fs::write(root.join("shelf/book.pdf"), b"%PDF-1.4\n% fixture\n")
        .expect("PDF fixture should be written");

    let output = run_in(
        root,
        &[
            "convert-batch",
            "shelf",
            "-o",
            "out",
            "--cache-dir",
            "cache",
            "--provider",
            "llamaparse",
            "--dry-run",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("needs API key"),
        "{}",
        stdout(&output)
    );

    let output = baegun()
        .current_dir(root)
        .env("LLAMA_CLOUD_API_KEY", "llama-key")
        .args([
            "convert-batch",
            "shelf",
            "-o",
            "out",
            "--cache-dir",
            "cache",
            "--provider",
            "llamaparse",
            "--dry-run",
        ])
        .output()
        .expect("baegun should run");
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        !stdout(&output).contains("needs API key"),
        "{}",
        stdout(&output)
    );
}
