use baegun_core::{
    convert_pdf_to_epub, convert_pdf_to_epub_with_progress, convert_to_epub,
    convert_to_epub_with_progress, convert_to_epub_with_progress_and_cancel, CancelToken,
    ConvertConfig, ConvertStage, ErrorKind, TableFormat,
};
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::FileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

struct TestWorkspace {
    root: PathBuf,
}

impl TestWorkspace {
    fn new(name: &str) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let root = env::temp_dir().join(format!(
            "baegun-core-integration-{name}-{}-{timestamp}",
            process::id()
        ));
        fs::create_dir_all(&root).expect("temporary workspace should be created");
        Self { root }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

impl Drop for TestWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn converts_cached_ocr_fixture_to_epub() {
    let workspace = TestWorkspace::new("cached-conversion");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");

    if let Some(parent) = input_pdf.parent() {
        fs::create_dir_all(parent).expect("input directory should be created");
    }

    let pdf_bytes = b"%PDF-1.4\n% Baegun test fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");

    let cfg = fixture_config(input_pdf.clone(), output_epub.clone(), cache_dir.clone());
    seed_cache_from_fixture(&cfg, pdf_bytes);

    let summary = convert_pdf_to_epub(&cfg).expect("cached fixture conversion should succeed");

    assert!(summary.cache_hit);
    assert_eq!(summary.pages_processed, 2);
    assert_eq!(summary.chapters, 2);
    assert_eq!(summary.images, 1);
    assert!(summary.warnings.is_empty());
    assert_eq!(summary.output_path, output_epub);
    assert_eq!(summary.title, "Fixture Book");
    assert_eq!(summary.language, "en");

    let mut archive = ZipArchive::new(File::open(&summary.output_path).expect("epub should exist"))
        .expect("epub archive should be readable");
    let entry_names = zip_entry_names(&mut archive);

    assert!(entry_names.contains(&"mimetype".to_string()));
    assert!(entry_names.contains(&"META-INF/container.xml".to_string()));
    assert!(entry_names.contains(&"OEBPS/content.opf".to_string()));
    assert!(entry_names.contains(&"OEBPS/nav.xhtml".to_string()));
    assert!(!entry_names.contains(&"OEBPS/text/cover.xhtml".to_string()));
    assert!(entry_names.contains(&"OEBPS/styles/book.css".to_string()));
    assert!(entry_names
        .iter()
        .any(|name| name.starts_with("OEBPS/text/chapter-001-")));
    assert!(entry_names
        .iter()
        .any(|name| name.starts_with("OEBPS/text/chapter-002-")));
    assert!(entry_names
        .iter()
        .any(|name| name.starts_with("OEBPS/images/")));

    let chapter_one_path = entry_names
        .iter()
        .find(|name| name.starts_with("OEBPS/text/chapter-001-"))
        .expect("first chapter entry should exist");
    let chapter_one = read_zip_entry(&mut archive, chapter_one_path);

    assert!(chapter_one.contains("<table>"));
    assert!(chapter_one.contains("../images/"));
    assert!(!chapter_one.contains("[table-main.html](table-main.html)"));

    let content_opf = read_zip_entry(&mut archive, "OEBPS/content.opf");
    assert!(content_opf.contains("properties=\"cover-image\""));
    assert!(content_opf.contains("href=\"images/img-cover.png\""));
    assert!(!content_opf.contains("href=\"text/cover.xhtml\""));
    assert!(!content_opf.contains("idref=\"cover\""));
}

#[test]
fn cached_pdf_pages_are_stitched_before_epub_packaging() {
    let workspace = TestWorkspace::new("stitched-pages");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");

    if let Some(parent) = input_pdf.parent() {
        fs::create_dir_all(parent).expect("input directory should be created");
    }

    let pdf_bytes = b"%PDF-1.4\n% Baegun page stitching fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");

    let cfg = fixture_config(input_pdf, output_epub, cache_dir);
    seed_cache_json(
        &cfg,
        pdf_bytes,
        r##"{
  "model": "mistral-ocr-latest",
  "pages": [
    {
      "index": 0,
      "markdown": "# Fixture Book\n\nThere are no mice in the air, I'm afraid, but you"
    },
    {
      "index": 1,
      "markdown": "might catch a bat, and that's very like a mouse.\n\nA complete paragraph follows."
    }
  ]
}"##,
    );

    let summary = convert_pdf_to_epub(&cfg).expect("stitched fixture conversion should succeed");
    let mut archive = ZipArchive::new(File::open(&summary.output_path).expect("epub should exist"))
        .expect("epub archive should be readable");
    let chapter_path = zip_entry_names(&mut archive)
        .into_iter()
        .find(|name| name.starts_with("OEBPS/text/chapter-001-"))
        .expect("chapter entry should exist");
    let chapter = read_zip_entry(&mut archive, &chapter_path);

    assert!(chapter.contains("but you might catch a bat"), "{chapter}");
    assert!(
        !chapter.contains("but you</p>"),
        "page continuation must not become a new paragraph: {chapter}"
    );
}

#[test]
fn pdf_comic_keeps_text_pages_and_uses_page_images() {
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine;

    let workspace = TestWorkspace::new("pdf-comic-text-page");
    let input_pdf = workspace.path("input/comic.pdf");
    let output_epub = workspace.path("output/comic.epub");
    let cache_dir = workspace.path("cache");
    fs::create_dir_all(input_pdf.parent().expect("input parent should exist"))
        .expect("input directory should be created");

    let pdf_bytes = b"%PDF-1.4\n% Baegun comic fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");
    let encoded = BASE64.encode(png_with_text("page", "IMG"));
    let fixture = format!(
        r#"{{
  "pages": [
    {{
      "index": 0,
      "markdown": "![img-001.png](img-001.png)",
      "images": [{{"id": "img-001.png", "image_base64": "{encoded}"}}]
    }},
    {{
      "index": 1,
      "markdown": "To be continued on the next page\n\n![Earlier page](../images/img-001.png)",
      "images": []
    }},
    {{
      "index": 2,
      "markdown": "The final page\n\n![Missing](../images/missing.png)",
      "images": []
    }}
  ]
}}"#
    );
    let mut cfg = fixture_config(input_pdf, output_epub.clone(), cache_dir);
    cfg.comic_mode = true;
    seed_cache_json(&cfg, pdf_bytes, &fixture);

    let summary = convert_pdf_to_epub(&cfg).expect("cached comic conversion should succeed");
    assert_eq!(summary.pages_processed, 3);
    assert_eq!(summary.chapters, 3);
    assert_eq!(summary.images, 1);

    let mut archive = ZipArchive::new(File::open(&output_epub).expect("EPUB should exist"))
        .expect("EPUB should be readable");
    let names = zip_entry_names(&mut archive);
    let text_chapter = names
        .iter()
        .find(|name| name.starts_with("OEBPS/text/chapter-002-"))
        .expect("text-only comic page should be kept as a chapter");
    let chapter = read_zip_entry(&mut archive, text_chapter);
    assert!(chapter.contains("To be continued on the next page"));
    assert!(chapter.contains("Page 2"));
    assert!(!chapter.contains("<img"));
    let last_chapter = names
        .iter()
        .find(|name| name.starts_with("OEBPS/text/chapter-003-"))
        .expect("the last page should survive a missing image");
    let last = read_zip_entry(&mut archive, last_chapter);
    assert!(last.contains("The final page"));
    assert!(!last.contains("<img"));
    assert!(!last.contains("missing.png"));
}

#[test]
fn disabled_body_images_still_uses_first_page_image_as_cover() {
    let workspace = TestWorkspace::new("cover-without-body-images");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");

    if let Some(parent) = input_pdf.parent() {
        fs::create_dir_all(parent).expect("input directory should be created");
    }

    let pdf_bytes = b"%PDF-1.4\n% Baegun cover fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");

    let mut cfg = fixture_config(input_pdf.clone(), output_epub, cache_dir);
    cfg.include_images = false;
    seed_cache_from_fixture(&cfg, pdf_bytes);

    let summary = convert_pdf_to_epub(&cfg).expect("cached fixture conversion should succeed");
    assert_eq!(summary.images, 1);

    let mut archive = ZipArchive::new(File::open(&summary.output_path).expect("epub should exist"))
        .expect("epub archive should be readable");
    let chapter_one_path = zip_entry_names(&mut archive)
        .into_iter()
        .find(|name| name.starts_with("OEBPS/text/chapter-001-"))
        .expect("first chapter entry should exist");
    let chapter_one = read_zip_entry(&mut archive, &chapter_one_path);
    assert!(!chapter_one.contains("../images/"));

    let names = zip_entry_names(&mut archive);
    assert!(names.contains(&"OEBPS/text/cover.xhtml".to_string()));
    let cover = read_zip_entry(&mut archive, "OEBPS/text/cover.xhtml");
    assert!(cover.contains("../images/img-cover.png"));

    let content_opf = read_zip_entry(&mut archive, "OEBPS/content.opf");
    assert!(content_opf.contains("properties=\"cover-image\""));
    assert!(content_opf.contains("href=\"images/img-cover.png\""));
    assert!(content_opf.contains("href=\"text/cover.xhtml\""));
}

#[test]
fn conversion_summary_reports_skipped_ocr_images() {
    let workspace = TestWorkspace::new("skipped-image-warning");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");

    if let Some(parent) = input_pdf.parent() {
        fs::create_dir_all(parent).expect("input directory should be created");
    }

    let pdf_bytes = b"%PDF-1.4\n% Baegun warning fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");

    let cfg = fixture_config(input_pdf.clone(), output_epub, cache_dir);
    seed_cache_json(
        &cfg,
        pdf_bytes,
        r##"{
  "pages": [
    {
      "index": 0,
      "markdown": "# Chapter One\n\n![bad](bad.jpeg)\n\n![ok](ok.png)",
      "images": [
        { "id": "bad.jpeg", "image_base64": "@@@not base64@@@" },
        {
          "id": "ok.png",
          "image_base64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR4nGP4DwQACfsD/fteaysAAAAASUVORK5CYII="
        }
      ]
    }
  ]
}"##,
    );

    let summary = convert_pdf_to_epub(&cfg).expect("cached fixture conversion should succeed");
    assert_eq!(summary.images, 1);
    assert_eq!(
        summary.warnings,
        vec![
            "Skipped 1 OCR picture on page 1: missing, invalid, or unsupported image data."
                .to_string()
        ]
    );
}

#[test]
fn pdf_info_metadata_populates_epub_opf() {
    let workspace = TestWorkspace::new("pdf-info-metadata");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");

    if let Some(parent) = input_pdf.parent() {
        fs::create_dir_all(parent).expect("input directory should be created");
    }

    let pdf_bytes = br#"%PDF-1.4
1 0 obj
<< /Title (Metadata Title) /Author (Metadata Author) /Publisher (Baegun Press) /Subject (Metadata description) /Keywords (conversion, epub) /Lang (fr) >>
endobj
"#;
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");

    let cfg = fixture_config(input_pdf.clone(), output_epub, cache_dir);
    seed_cache_json(
        &cfg,
        pdf_bytes,
        r##"{
  "model": "mistral-ocr-latest",
  "pages": [
    {
      "index": 0,
      "markdown": "![Cover](img-cover.png)",
      "images": [
        {
          "id": "img-cover.png",
          "image_base64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR4nGP4DwQACfsD/fteaysAAAAASUVORK5CYII="
        }
      ]
    },
    {
      "index": 1,
      "markdown": "# Chapter One\n\nReadable content."
    }
  ]
}"##,
    );

    let summary = convert_pdf_to_epub(&cfg).expect("cached fixture conversion should succeed");
    let mut archive = ZipArchive::new(File::open(&summary.output_path).expect("epub should exist"))
        .expect("epub archive should be readable");
    let content_opf = read_zip_entry(&mut archive, "OEBPS/content.opf");

    assert!(content_opf.contains("<dc:title id=\"title\">Metadata Title</dc:title>"));
    assert!(content_opf.contains("<dc:creator id=\"creator\">Metadata Author</dc:creator>"));
    assert!(content_opf.contains("<dc:language>fr</dc:language>"));
    assert!(content_opf.contains("<dc:publisher>Baegun Press</dc:publisher>"));
    assert!(content_opf.contains("<dc:description>Metadata description</dc:description>"));
    assert!(content_opf.contains("<dc:subject>conversion</dc:subject>"));
    assert!(content_opf.contains("<dc:subject>epub</dc:subject>"));
}

#[test]
fn explicit_configured_language_overrides_pdf_info_language() {
    let workspace = TestWorkspace::new("explicit-language");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");

    if let Some(parent) = input_pdf.parent() {
        fs::create_dir_all(parent).expect("input directory should be created");
    }

    let pdf_bytes = br#"%PDF-1.4
1 0 obj
<< /Title (Metadata Title) /Lang (fr) >>
endobj
"#;
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");

    let mut cfg = fixture_config(input_pdf, output_epub, cache_dir);
    cfg.language = "en".to_string();
    seed_cache_from_fixture(&cfg, pdf_bytes);

    let summary = convert_pdf_to_epub(&cfg).expect("cached fixture conversion should succeed");
    let mut archive = ZipArchive::new(File::open(&summary.output_path).expect("epub should exist"))
        .expect("epub archive should be readable");
    let content_opf = read_zip_entry(&mut archive, "OEBPS/content.opf");

    assert!(content_opf.contains("<dc:language>en</dc:language>"));
}

#[test]
fn rejects_invalid_configured_language_before_work() {
    let workspace = TestWorkspace::new("invalid-language");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");
    fs::create_dir_all(input_pdf.parent().expect("input should have a parent"))
        .expect("input directory should be created");
    fs::write(&input_pdf, b"%PDF-1.4\n% Invalid language fixture\n")
        .expect("input PDF fixture should be written");

    let mut cfg = fixture_config(input_pdf, output_epub, cache_dir);
    cfg.language = "not a language".to_string();
    cfg.no_cache = true;

    let error = convert_pdf_to_epub(&cfg).expect_err("invalid language should be rejected");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("Unsupported language"));
}

#[test]
fn progress_callback_reports_expected_stage_sequence() {
    let workspace = TestWorkspace::new("progress-sequence");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");

    if let Some(parent) = input_pdf.parent() {
        fs::create_dir_all(parent).expect("input directory should be created");
    }

    let pdf_bytes = b"%PDF-1.4\n% Baegun progress fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");

    let cfg = fixture_config(input_pdf.clone(), output_epub.clone(), cache_dir.clone());
    seed_cache_from_fixture(&cfg, pdf_bytes);

    let mut stages = Vec::<ConvertStage>::new();
    let summary = convert_pdf_to_epub_with_progress(&cfg, |progress| {
        stages.push(progress.stage);
    })
    .expect("conversion with progress callback should succeed");

    assert!(summary.cache_hit);
    assert_eq!(stages.first(), Some(&ConvertStage::ReadingInput));
    assert!(stages.contains(&ConvertStage::Ocr));
    assert!(stages.contains(&ConvertStage::Normalize));
    assert!(stages.contains(&ConvertStage::PackageEpub));
    assert!(!stages.contains(&ConvertStage::Validate));
    assert_eq!(stages.last(), Some(&ConvertStage::Complete));
}

#[test]
fn pre_canceled_pdf_conversion_writes_no_output() {
    let workspace = TestWorkspace::new("cancel-pdf");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");
    fs::create_dir_all(input_pdf.parent().unwrap()).unwrap();
    let pdf_bytes = b"%PDF-1.4\n% cancellation fixture\n";
    fs::write(&input_pdf, pdf_bytes).unwrap();
    let cfg = fixture_config(input_pdf, output_epub.clone(), cache_dir);
    seed_cache_from_fixture(&cfg, pdf_bytes);

    let cancel = CancelToken::new();
    cancel.cancel();
    let error = convert_to_epub_with_progress_and_cancel(&cfg, |_| {}, &cancel)
        .expect_err("pre-canceled conversion should stop");
    assert_eq!(error.kind, ErrorKind::Internal);
    assert!(error.message.contains("cancelled"));
    assert!(!output_epub.exists());
}

#[test]
fn pre_canceled_cbz_conversion_writes_no_output() {
    let workspace = TestWorkspace::new("cancel-cbz");
    let input_cbz = workspace.path("book.cbz");
    let output_epub = workspace.path("output/book.epub");
    write_cbz(&input_cbz, &[("page-1.png", &png_with_text("page", "ONE"))]);
    let cfg = fixture_config(input_cbz, output_epub.clone(), workspace.path("cache"));

    let cancel = CancelToken::new();
    cancel.cancel();
    let error = convert_to_epub_with_progress_and_cancel(&cfg, |_| {}, &cancel)
        .expect_err("pre-canceled CBZ conversion should stop");
    assert_eq!(error.kind, ErrorKind::Internal);
    assert!(error.message.contains("cancelled"));
    assert!(!output_epub.exists());
}

#[test]
fn cache_miss_without_api_key_returns_bad_args_error() {
    let workspace = TestWorkspace::new("missing-api-key");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");

    if let Some(parent) = input_pdf.parent() {
        fs::create_dir_all(parent).expect("input directory should be created");
    }

    fs::write(&input_pdf, b"%PDF-1.4\n% Missing key test\n")
        .expect("input PDF fixture should be written");

    let mut cfg = fixture_config(input_pdf, output_epub, cache_dir);
    cfg.no_cache = true;
    cfg.api_key = None;

    let error = convert_pdf_to_epub(&cfg).expect_err("missing API key should fail");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("Missing API key"));
}

#[test]
fn rejects_exact_same_input_and_output_without_changing_source() {
    let workspace = TestWorkspace::new("same-path");
    let input_pdf = workspace.path("book.pdf");
    let pdf_bytes = b"%PDF-1.4\n% Exact identity fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");

    assert_same_file_rejected(
        input_pdf.clone(),
        input_pdf,
        workspace.path("cache"),
        pdf_bytes,
    );
}

#[test]
fn rejects_cbz_as_its_own_output_without_changing_it() {
    let workspace = TestWorkspace::new("cbz-same-path");
    let input_cbz = workspace.path("book.cbz");
    write_cbz(&input_cbz, &[("1.png", &png_with_text("page", "ONE"))]);
    let cbz_bytes = fs::read(&input_cbz).expect("CBZ should be readable");

    assert_same_file_rejected(
        input_cbz.clone(),
        input_cbz,
        workspace.path("cache"),
        &cbz_bytes,
    );
}

#[test]
fn rejects_noncanonical_input_alias_without_changing_source() {
    let workspace = TestWorkspace::new("noncanonical-alias");
    let input_dir = workspace.path("input");
    fs::create_dir_all(&input_dir).expect("input directory should be created");
    let input_pdf = input_dir.join("book.pdf");
    let output_alias = input_dir.join("..").join("input").join("book.pdf");
    let pdf_bytes = b"%PDF-1.4\n% Noncanonical identity fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");

    assert_same_file_rejected(input_pdf, output_alias, workspace.path("cache"), pdf_bytes);
}

#[cfg(any(unix, windows))]
#[test]
fn rejects_hard_link_output_without_changing_source() {
    let workspace = TestWorkspace::new("hard-link-alias");
    let input_pdf = workspace.path("book.pdf");
    let output_alias = workspace.path("book.epub");
    let pdf_bytes = b"%PDF-1.4\n% Hard link identity fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");
    fs::hard_link(&input_pdf, &output_alias).expect("hard link should be created");

    assert_same_file_rejected(input_pdf, output_alias, workspace.path("cache"), pdf_bytes);
}

#[cfg(unix)]
#[test]
fn rejects_symlink_output_without_changing_source() {
    use std::os::unix::fs::symlink;

    let workspace = TestWorkspace::new("symlink-alias");
    let input_pdf = workspace.path("book.pdf");
    let output_alias = workspace.path("book.epub");
    let pdf_bytes = b"%PDF-1.4\n% Symlink identity fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");
    symlink(&input_pdf, &output_alias).expect("symlink should be created");

    assert_same_file_rejected(input_pdf, output_alias, workspace.path("cache"), pdf_bytes);
}

#[test]
fn successful_conversion_atomically_replaces_existing_destination() {
    let workspace = TestWorkspace::new("replace-existing");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");
    fs::create_dir_all(input_pdf.parent().expect("input should have a parent"))
        .expect("input directory should be created");
    fs::create_dir_all(output_epub.parent().expect("output should have a parent"))
        .expect("output directory should be created");

    let pdf_bytes = b"%PDF-1.4\n% Atomic replacement fixture\n";
    let old_destination = b"existing destination bytes";
    fs::write(&input_pdf, pdf_bytes).expect("input PDF fixture should be written");
    fs::write(&output_epub, old_destination).expect("existing destination should be written");

    let cfg = fixture_config(input_pdf, output_epub.clone(), cache_dir);
    seed_cache_from_fixture(&cfg, pdf_bytes);
    convert_pdf_to_epub(&cfg).expect("cached fixture conversion should succeed");

    assert_ne!(
        fs::read(&output_epub).expect("replacement EPUB should be readable"),
        old_destination
    );
    ZipArchive::new(File::open(output_epub).expect("replacement EPUB should exist"))
        .expect("replacement EPUB should be a readable zip archive");
}

fn assert_same_file_rejected(
    input_pdf: PathBuf,
    output_epub: PathBuf,
    cache_dir: PathBuf,
    expected_source_bytes: &[u8],
) {
    let mut cfg = fixture_config(input_pdf.clone(), output_epub.clone(), cache_dir);
    cfg.no_cache = true;
    cfg.api_key = None;

    let error = convert_to_epub(&cfg)
        .expect_err("filesystem-identical input and output should be rejected");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("same filesystem file"));
    assert_eq!(
        fs::read(&input_pdf).expect("source should remain readable"),
        expected_source_bytes
    );
    assert_eq!(
        fs::read(&output_epub).expect("output alias should remain readable"),
        expected_source_bytes
    );
}

#[cfg(unix)]
#[test]
fn hanging_epubcheck_fails_conversion_and_preserves_destination() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = TestWorkspace::new("epubcheck-timeout");
    let input_pdf = workspace.path("input/book.pdf");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");
    fs::create_dir_all(input_pdf.parent().expect("input parent"))
        .expect("input directory should be created");
    fs::create_dir_all(output_epub.parent().expect("output parent"))
        .expect("output directory should be created");
    let pdf_bytes = b"%PDF-1.4\n% validation timeout fixture\n";
    fs::write(&input_pdf, pdf_bytes).expect("input fixture should be written");
    let original_destination = b"existing destination bytes";
    fs::write(&output_epub, original_destination).expect("destination fixture should be written");

    let script = workspace.path("hang-epubcheck.sh");
    fs::write(&script, "#!/bin/sh\nsleep 30\nexit 0\n").expect("script should be written");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))
        .expect("script should be executable");

    let mut cfg = fixture_config(input_pdf, output_epub.clone(), cache_dir);
    seed_cache_from_fixture(&cfg, pdf_bytes);
    cfg.validate = true;
    cfg.epubcheck_bin = script.to_string_lossy().into_owned();
    cfg.epubcheck_timeout_secs = 1;

    let error = convert_pdf_to_epub(&cfg).expect_err("hanging validator must fail");
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(error.message.contains("timed out"), "{}", error.message);
    assert_eq!(
        fs::read(&output_epub).expect("destination should remain readable"),
        original_destination
    );
}

#[test]
fn pdf_checks_destination_before_requiring_api_key_or_reading_content() {
    let workspace = TestWorkspace::new("destination-preflight");
    let input_pdf = workspace.path("input/book.pdf");
    let output_directory = workspace.path("output-dir");
    let cache_dir = workspace.path("cache");
    fs::create_dir_all(input_pdf.parent().expect("input parent"))
        .expect("input directory should be created");
    fs::create_dir_all(&output_directory).expect("output directory should be created");
    fs::write(&input_pdf, b"%PDF-1.4\n% preflight fixture\n")
        .expect("input PDF fixture should be written");

    let mut cfg = fixture_config(input_pdf.clone(), output_directory, cache_dir.clone());
    cfg.no_cache = true;
    cfg.api_key = None;

    let error = convert_pdf_to_epub(&cfg)
        .expect_err("a directory destination should be rejected before OCR");
    assert_eq!(error.kind, ErrorKind::Epub);
    assert!(
        error.message.contains("Output path is a directory"),
        "{}",
        error.message
    );
    assert!(!cache_dir.exists(), "preflight must run before cache work");
}

#[test]
fn pdf_checks_output_parent_before_requiring_api_key() {
    let workspace = TestWorkspace::new("destination-parent-home");
    let input_pdf = workspace.path("input/book.pdf");
    let blocked_parent = workspace.path("not-a-directory");
    let output_epub = blocked_parent.join("book.epub");
    let cache_dir = workspace.path("cache");
    fs::create_dir_all(input_pdf.parent().expect("input parent"))
        .expect("input directory should be created");
    fs::write(&input_pdf, b"%PDF-1.4\n% preflight parent fixture\n")
        .expect("input PDF fixture should be written");
    fs::write(&blocked_parent, b"file where a directory is needed")
        .expect("blocked parent fixture should be written");

    let mut cfg = fixture_config(input_pdf, output_epub, cache_dir.clone());
    cfg.no_cache = true;
    cfg.api_key = None;

    let error = convert_pdf_to_epub(&cfg)
        .expect_err("an invalid destination parent should be rejected before OCR");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(
        !error.message.contains("Missing API key"),
        "{}",
        error.message
    );
    assert!(!cache_dir.exists());
}

#[test]
fn converts_cbz_to_fixed_layout_epub_without_ocr() {
    let workspace = TestWorkspace::new("cbz-conversion");
    let input_cbz = workspace.path("input/book.cbz");
    let output_epub = workspace.path("output/book.epub");
    let cache_dir = workspace.path("cache");
    fs::create_dir_all(input_cbz.parent().expect("input parent should exist"))
        .expect("input directory should be created");

    let page_two = png_with_text("page", "TWO");
    let page_ten = png_with_text("page", "TEN");
    write_cbz(
        &input_cbz,
        &[
            (
                "ComicInfo.xml",
                br#"<ComicInfo><Title>Archive Title</Title><Writer>Archive Writer</Writer><Publisher>Archive Press</Publisher><Summary>Archive summary</Summary><LanguageISO>ja</LanguageISO><Manga>YesAndRightToLeft</Manga><Pages><Page Image="0" Type="Story"/><Page Image="1" Type="FrontCover"/></Pages></ComicInfo>"#,
            ),
            ("pages/10.bin", &page_ten),
            ("pages/2.png", &page_two),
            ("__MACOSX/._2.png", b"ignored resource fork"),
        ],
    );
    let source_hash = format!(
        "{:x}",
        Sha256::digest(fs::read(&input_cbz).expect("CBZ source should be readable"))
    );

    let mut cfg = fixture_config(input_cbz, output_epub.clone(), cache_dir);
    cfg.title = Some("Explicit Title".to_string());
    cfg.api_key = None;
    let mut progress = Vec::new();
    let summary = convert_to_epub_with_progress(&cfg, |event| {
        progress.push((event.stage, event.message.clone()));
    })
    .expect("CBZ conversion should not require an API key");

    assert_eq!(summary.output_path, output_epub);
    assert_eq!(summary.pages_processed, 2);
    assert_eq!(summary.chapters, 2);
    assert_eq!(summary.images, 2);
    assert_eq!(summary.title, "Explicit Title");
    assert_eq!(summary.language, "ja");
    assert!(!summary.cache_hit);
    assert!(!progress
        .iter()
        .any(|(stage, _)| *stage == ConvertStage::Ocr));
    assert!(!progress.iter().any(|(_, message)| {
        let message = message.to_ascii_lowercase();
        message.contains("ocr") || message.contains("cache")
    }));

    let mut archive = ZipArchive::new(File::open(&output_epub).expect("EPUB should exist"))
        .expect("EPUB should be readable");
    let names = zip_entry_names(&mut archive);
    assert!(!names.contains(&"OEBPS/text/cover.xhtml".to_string()));

    let opf = read_zip_entry(&mut archive, "OEBPS/content.opf");
    assert!(opf.contains("<dc:title id=\"title\">Explicit Title</dc:title>"));
    assert!(opf.contains("<dc:creator id=\"creator\">Archive Writer</dc:creator>"));
    assert!(opf.contains("<dc:language>ja</dc:language>"));
    assert!(opf.contains("<dc:publisher>Archive Press</dc:publisher>"));
    assert!(opf.contains("<dc:description>Archive summary</dc:description>"));
    assert!(opf.contains(&format!(
        "<dc:identifier id=\"bookid\">urn:sha256:{source_hash}</dc:identifier>"
    )));
    assert!(opf.contains("<meta property=\"rendition:layout\">pre-paginated</meta>"));
    assert!(opf.contains("<meta property=\"rendition:orientation\">auto</meta>"));
    assert!(opf.contains("<meta property=\"rendition:spread\">auto</meta>"));
    assert!(opf.contains("page-progression-direction=\"rtl\""));
    assert!(opf.contains(
        "href=\"images/page-0002.png\" media-type=\"image/png\" properties=\"cover-image\""
    ));
    assert_eq!(opf.matches("<itemref ").count(), 2);

    let nav = read_zip_entry(&mut archive, "OEBPS/nav.xhtml");
    assert!(nav.contains("epub:type=\"page-list\""));
    let first_page = read_zip_entry(&mut archive, "OEBPS/text/page-0001.xhtml");
    assert!(first_page.contains("name=\"viewport\" content=\"width=1, height=1\""));
    assert!(first_page.contains("<html class=\"fixed-layout\""));
    assert!(first_page.contains("../images/page-0001.png"));
    let css = read_zip_entry(&mut archive, "OEBPS/styles/book.css");
    assert!(!css.contains("100vh"));
    assert!(css.contains(".fixed-layout"));

    let mut first_image = archive
        .by_name("OEBPS/images/page-0001.png")
        .expect("first image should exist");
    assert_eq!(first_image.compression(), CompressionMethod::Stored);
    let mut first_image_bytes = Vec::new();
    first_image
        .read_to_end(&mut first_image_bytes)
        .expect("first image should read");
    assert!(first_image_bytes.windows(3).any(|window| window == b"TWO"));
}

#[test]
fn cbz_rejects_page_selection() {
    let workspace = TestWorkspace::new("cbz-page-selection");
    let input_cbz = workspace.path("book.cbz");
    let output_epub = workspace.path("book.epub");
    write_cbz(&input_cbz, &[("page-1.png", &png_with_text("page", "ONE"))]);

    let mut cfg = fixture_config(input_cbz, output_epub, workspace.path("cache"));
    cfg.pages = Some("1-10".to_string());
    let error = convert_to_epub(&cfg).expect_err("CBZ page selection should be rejected");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("only supported for PDF"));
}

#[test]
fn cbz_conversion_reports_transformed_and_skipped_pages() {
    let workspace = TestWorkspace::new("cbz-warnings");
    let input_cbz = workspace.path("input/book.cbz");
    let output_epub = workspace.path("output/book.epub");
    fs::create_dir_all(input_cbz.parent().expect("input parent should exist"))
        .expect("input directory should be created");

    let mut bmp = Vec::new();
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 2, image::Rgb([10, 20, 30])))
        .write_to(&mut Cursor::new(&mut bmp), image::ImageFormat::Bmp)
        .expect("test BMP should encode");

    write_cbz(
        &input_cbz,
        &[("01.bmp", &bmp), ("02.tif", b"not a supported image")],
    );
    let cfg = fixture_config(input_cbz, output_epub, workspace.path("cache"));
    let summary = convert_to_epub(&cfg).expect("BMP page should convert");
    assert_eq!(summary.pages_processed, 1);
    assert!(summary
        .warnings
        .iter()
        .any(|warning| warning.contains("1 BMP page") && warning.contains("converted to")));
    assert!(summary
        .warnings
        .iter()
        .any(|warning| warning.contains("02.tif") && warning.contains("left out")));
}

#[test]
fn cbz_skips_malformed_and_unsupported_pages_with_warnings() {
    let workspace = TestWorkspace::new("cbz-malformed-page");
    let input_cbz = workspace.path("input/book.cbz");
    let output_epub = workspace.path("output/book.epub");
    fs::create_dir_all(input_cbz.parent().expect("input parent should exist"))
        .expect("input directory should be created");
    let good = png_with_text("page", "GOOD");
    write_cbz(
        &input_cbz,
        &[
            ("01.png", &good),
            ("02.jpg", b"\xff\xd8not a complete jpeg"),
            ("03.tif", b"not a supported image"),
        ],
    );
    let cfg = fixture_config(input_cbz, output_epub.clone(), workspace.path("cache"));
    let summary = convert_to_epub(&cfg).expect("book should keep readable pages");
    assert_eq!(summary.pages_processed, 1);
    assert_eq!(summary.images, 1);
    assert!(summary
        .warnings
        .iter()
        .any(|warning| { warning.contains("Page '02.jpg' was left out because it is damaged:") }));
    assert!(summary.warnings.iter().any(|warning| {
        warning.contains("Page '03.tif' was left out because its format is not supported.")
    }));

    let mut archive = ZipArchive::new(File::open(&output_epub).expect("EPUB should exist"))
        .expect("EPUB should be readable");
    let names = zip_entry_names(&mut archive);
    assert!(names.contains(&"OEBPS/text/page-0001.xhtml".to_string()));
    assert!(!names.contains(&"OEBPS/text/page-0002.xhtml".to_string()));
}

#[test]
fn cbz_fails_when_every_page_is_malformed() {
    let workspace = TestWorkspace::new("cbz-all-malformed");
    let input_cbz = workspace.path("input/book.cbz");
    fs::create_dir_all(input_cbz.parent().expect("input parent should exist"))
        .expect("input directory should be created");
    write_cbz(&input_cbz, &[("01.jpg", b"\xff\xd8not a complete jpeg")]);
    let cfg = fixture_config(
        input_cbz,
        workspace.path("output/book.epub"),
        workspace.path("cache"),
    );
    let error = convert_to_epub(&cfg).expect_err("no readable pages must fail");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error
        .message
        .starts_with("No page of this comic could be read. Page '01.jpg'"));
}

#[test]
fn cbz_skips_crc_damaged_page_with_warning() {
    let workspace = TestWorkspace::new("cbz-crc-damaged");
    let input_cbz = workspace.path("input/book.cbz");
    let output_epub = workspace.path("output/book.epub");
    fs::create_dir_all(input_cbz.parent().expect("input parent should exist"))
        .expect("input directory should be created");
    write_cbz(
        &input_cbz,
        &[
            ("01.png", &png_with_text("page", "ONE")),
            ("02.png", &png_with_text("page", "TWO")),
            ("03.png", &png_with_text("page", "THREE")),
        ],
    );
    corrupt_zip_entry_crc(&input_cbz, "02.png");
    let cfg = fixture_config(input_cbz, output_epub.clone(), workspace.path("cache"));
    let summary = convert_to_epub(&cfg).expect("CRC-damaged page should be skipped");
    assert_eq!(summary.pages_processed, 2);
    assert_eq!(summary.images, 2);
    let warning = summary
        .warnings
        .iter()
        .find(|warning| warning.contains("'02.png'"))
        .expect("damaged page warning should be present");
    assert!(warning.starts_with("Page '02.png' was left out because it is damaged:"));
    let lower = warning.to_ascii_lowercase();
    assert!(lower.contains("checksum") || lower.contains("crc"));
    assert!(!warning.ends_with(".."));
}

#[test]
fn cbz_aggregates_damaged_and_unsupported_warnings() {
    let workspace = TestWorkspace::new("cbz-damaged-aggregate");
    let input_cbz = workspace.path("input/book.cbz");
    let output_epub = workspace.path("output/book.epub");
    fs::create_dir_all(input_cbz.parent().expect("input parent should exist"))
        .expect("input directory should be created");
    write_cbz(
        &input_cbz,
        &[
            ("01.png", &png_with_text("page", "ONE")),
            ("02.jpg", b"\xff\xd8broken"),
            ("03.jpg", b"\xff\xd8broken"),
            ("04.tif", b"not a supported image"),
            ("05.svg", b"not a supported image"),
        ],
    );
    let cfg = fixture_config(input_cbz, output_epub, workspace.path("cache"));
    let summary = convert_to_epub(&cfg).expect("readable page should convert");
    assert_eq!(summary.pages_processed, 1);
    assert!(summary.warnings.iter().any(|warning| {
        warning == "2 pages were left out because they are damaged: '02.jpg', '03.jpg'."
    }));
    assert!(summary.warnings.iter().any(|warning| {
        warning
            == "2 pages were left out because their format is not supported: '04.tif', '05.svg'."
    }));
}

#[test]
fn rar_and_sevenzip_comics_get_actionable_errors() {
    let workspace = TestWorkspace::new("rar-comic");
    let input_cbz = workspace.path("input/comic.cbz");
    fs::create_dir_all(input_cbz.parent().expect("input parent should exist"))
        .expect("input directory should be created");
    fs::write(&input_cbz, b"Rar!\x1a\x07\x01\x00trailing").expect("fixture should be written");
    let cfg = fixture_config(
        input_cbz.clone(),
        workspace.path("output/comic.epub"),
        workspace.path("cache"),
    );
    let error = convert_to_epub(&cfg).expect_err("RAR bytes must be rejected");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("RAR archive"));
    assert!(error.message.contains(".cbz"));

    let cbr = workspace.path("input/comic.cbr");
    fs::write(&cbr, b"Rar!\x1a\x07\x01\x00trailing").expect("fixture should be written");
    let mut cbr_cfg = fixture_config(
        cbr,
        workspace.path("output/comic.epub"),
        workspace.path("cache"),
    );
    cbr_cfg.no_cache = true;
    let error = convert_to_epub(&cbr_cfg).expect_err(".cbr extension must be rejected");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains(".cbr"));
    assert!(error.message.contains(".cbz"));

    let sevenzip = workspace.path("input/other.cbz");
    fs::write(&sevenzip, b"7z\xbc\xaf\x27\x1cstuff").expect("fixture should be written");
    let cfg = fixture_config(
        sevenzip,
        workspace.path("output/comic.epub"),
        workspace.path("cache"),
    );
    let error = convert_to_epub(&cfg).expect_err("7z bytes must be rejected");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("7z archive"));
}

#[test]
fn truncated_zip_gets_a_hint() {
    let workspace = TestWorkspace::new("truncated-zip");
    let input_cbz = workspace.path("input/broken.cbz");
    fs::create_dir_all(input_cbz.parent().expect("input parent should exist"))
        .expect("input directory should be created");
    fs::write(&input_cbz, b"PK\x03\x04truncated").expect("fixture should be written");
    let cfg = fixture_config(
        input_cbz,
        workspace.path("output/broken.epub"),
        workspace.path("cache"),
    );
    let error = convert_to_epub(&cfg).expect_err("truncated ZIP must fail");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("Invalid CBZ ZIP archive"));
    assert!(error.message.contains("incomplete") || error.message.contains("not a ZIP"));
}

#[test]
fn cbz_maps_series_credits_dates_and_folder_navigation() {
    let workspace = TestWorkspace::new("cbz-metadata-navigation");
    let input_cbz = workspace.path("input/book.cbz");
    let output_epub = workspace.path("output/book.epub");
    fs::create_dir_all(input_cbz.parent().expect("input parent should exist"))
        .expect("input directory should be created");

    let page_one = png_with_text("page", "ONE");
    let page_two = png_with_text("page", "TWO");
    let page_three = png_with_text("page", "THREE");
    write_cbz(
        &input_cbz,
        &[
            (
                "ComicInfo.xml",
                br#"<ComicInfo><Title>Haruko</Title><Series>Haruko Stories</Series><Number>2</Number><Volume>1</Volume><Year>2012</Year><Month>4</Month><Writer>Yoshitoki Oima</Writer><Penciller>Artist Name</Penciller><Colorist>Colour Artist</Colorist><Genre>Drama, School</Genre><Tags>Comedy</Tags><ISBN>978-1-234-56789-0</ISBN><Web>https://example.com/haruko</Web><LanguageISO>ja</LanguageISO><Manga>YesAndRightToLeft</Manga></ComicInfo>"#,
            ),
            ("Chapter 1/01.png", &page_one),
            ("Chapter 1/02.png", &page_two),
            ("Chapter 2/01.png", &page_three),
        ],
    );
    let cfg = fixture_config(input_cbz, output_epub.clone(), workspace.path("cache"));
    let summary = convert_to_epub(&cfg).expect("CBZ should convert");
    assert_eq!(summary.pages_processed, 3);

    let mut archive = ZipArchive::new(File::open(&output_epub).expect("EPUB should exist"))
        .expect("EPUB should be readable");
    let opf = read_zip_entry(&mut archive, "OEBPS/content.opf");
    assert!(opf.contains("<dc:title id=\"title\">Haruko</dc:title>"));
    assert!(opf.contains("<dc:creator id=\"creator\">Yoshitoki Oima</dc:creator>"));
    assert!(opf.contains("<dc:subject>Drama</dc:subject>"));
    assert!(opf.contains("<dc:subject>School</dc:subject>"));
    assert!(opf.contains("<dc:subject>Comedy</dc:subject>"));
    assert!(opf.contains("<dc:date>2012-04</dc:date>"));
    assert!(opf
        .contains("<meta property=\"belongs-to-collection\" id=\"series\">Haruko Stories</meta>"));
    assert!(opf.contains("<meta refines=\"#series\" property=\"group-position\">2</meta>"));
    assert!(opf.contains("<meta property=\"schema:volumeNumber\">1</meta>"));
    assert!(opf.contains("<dc:contributor id=\"contributor-1\">Artist Name</dc:contributor>"));
    assert!(opf.contains(
        "<meta refines=\"#contributor-1\" property=\"role\" scheme=\"marc:relators\">ill</meta>"
    ));
    assert!(opf.contains("<dc:contributor id=\"contributor-2\">Colour Artist</dc:contributor>"));
    assert!(opf.contains(
        "<meta refines=\"#contributor-2\" property=\"role\" scheme=\"marc:relators\">clr</meta>"
    ));
    assert!(opf.contains("<dc:identifier>urn:isbn:9781234567890</dc:identifier>"));
    assert!(opf.contains("<dc:source>https://example.com/haruko</dc:source>"));
    assert!(opf.contains("page-progression-direction=\"rtl\""));

    let nav = read_zip_entry(&mut archive, "OEBPS/nav.xhtml");
    assert!(nav.contains("<a href=\"text/page-0001.xhtml\">Chapter 1</a>"));
    assert!(nav.contains("<a href=\"text/page-0003.xhtml\">Chapter 2</a>"));
    assert!(nav.contains("      <li><a href=\"text/page-0001.xhtml\">Page 1</a></li>"));
    assert!(nav.contains("epub:type=\"page-list\""));
}

#[test]
fn cbz_rejects_path_traversal_entries() {
    let workspace = TestWorkspace::new("cbz-traversal");
    let input_cbz = workspace.path("bad.cbz");
    let output_epub = workspace.path("bad.epub");
    write_cbz(
        &input_cbz,
        &[("../escape.png", &png_with_text("page", "BAD"))],
    );

    let cfg = fixture_config(input_cbz, output_epub, workspace.path("cache"));
    let error = convert_to_epub(&cfg).expect_err("traversal entry must be rejected");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("Unsafe CBZ entry path"));
}

#[test]
fn cbz_rejects_symlink_entries() {
    let workspace = TestWorkspace::new("cbz-symlink");
    let input_cbz = workspace.path("bad.cbz");
    let output_epub = workspace.path("bad.epub");
    let file = File::create(&input_cbz).expect("CBZ should be created");
    let mut zip = ZipWriter::new(file);
    zip.add_symlink("page.png", "target.png", FileOptions::default())
        .expect("symlink entry should be written");
    zip.finish().expect("CBZ should finish");

    let cfg = fixture_config(input_cbz, output_epub, workspace.path("cache"));
    let error = convert_to_epub(&cfg).expect_err("symlink entry must be rejected");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("symbolic link"));
}

#[test]
fn cbz_rejects_duplicate_root_comic_info() {
    let workspace = TestWorkspace::new("cbz-duplicate-comic-info");
    let input_cbz = workspace.path("bad.cbz");
    let output_epub = workspace.path("bad.epub");
    write_cbz(
        &input_cbz,
        &[
            ("ComicInfo.xml", b"<ComicInfo/>"),
            ("comicinfo.XML", b"<ComicInfo/>"),
            ("page.png", &png_with_text("page", "ONE")),
        ],
    );

    let cfg = fixture_config(input_cbz, output_epub, workspace.path("cache"));
    let error = convert_to_epub(&cfg).expect_err("duplicate ComicInfo must be rejected");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("duplicate root ComicInfo.xml"));
}

fn corrupt_zip_entry_crc(path: &PathBuf, target: &str) {
    let mut bytes = fs::read(path).expect("CBZ fixture should be readable");
    let mut index = 0;
    while index + 46 <= bytes.len() {
        if bytes[index..index + 4] == *b"PK\x01\x02" {
            let name_len = usize::from(u16::from_le_bytes([bytes[index + 28], bytes[index + 29]]));
            let extra_len = usize::from(u16::from_le_bytes([bytes[index + 30], bytes[index + 31]]));
            let comment_len =
                usize::from(u16::from_le_bytes([bytes[index + 32], bytes[index + 33]]));
            let name_start = index + 46;
            let name_end = name_start + name_len;
            if name_end <= bytes.len() && &bytes[name_start..name_end] == target.as_bytes() {
                for byte in &mut bytes[index + 16..index + 20] {
                    *byte ^= 0xff;
                }
                fs::write(path, bytes).expect("corrupted CBZ fixture should be written");
                return;
            }
            index = name_start + name_len + extra_len + comment_len;
        } else {
            index += 1;
        }
    }
    panic!("ZIP central directory entry '{target}' was not found");
}

#[test]
fn pdf_comic_reads_full_page_flate_image_without_api_key() {
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine;

    let workspace = TestWorkspace::new("pdf-comic-flate");
    let input_pdf = workspace.path("input/scan.pdf");
    let output_epub = workspace.path("output/scan.epub");
    fs::create_dir_all(input_pdf.parent().expect("input parent should exist"))
        .expect("input directory should be created");

    let width = 4_u32;
    let height = 6_u32;
    let mut pixels = Vec::new();
    for y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(&[(x * 60) as u8, (y * 40) as u8, 120]);
        }
    }
    let compressed = zlib_stored(&pixels);
    let pdf = image_pdf(&[PdfImagePage {
        filter: "FlateDecode",
        color_space: "DeviceRGB",
        width,
        height,
        image: &compressed,
        matrix: "4 0 0 6 0 0",
    }]);
    fs::write(&input_pdf, &pdf).expect("PDF fixture should be written");

    let mut cfg = fixture_config(input_pdf, output_epub.clone(), workspace.path("cache"));
    cfg.comic_mode = true;
    cfg.no_cache = true;
    cfg.api_key = None;
    let mut messages = Vec::new();
    let summary = convert_pdf_to_epub_with_progress(&cfg, |progress| {
        messages.push(progress.message.clone());
    })
    .expect("local PDF comic extraction should not need an API key");
    assert_eq!(summary.pages_processed, 1);
    assert_eq!(summary.chapters, 1);
    assert_eq!(summary.images, 1);
    assert!(!summary.cache_hit);
    assert!(messages.iter().any(|message| message.contains("locally")));
    assert!(!messages.iter().any(|message| message.contains("Uploading")));

    let mut archive = ZipArchive::new(File::open(&output_epub).expect("EPUB should exist"))
        .expect("EPUB should be readable");
    let opf = read_zip_entry(&mut archive, "OEBPS/content.opf");
    assert!(opf.contains("<dc:title id=\"title\">Scanned Comic</dc:title>"));
    assert!(opf.contains("<dc:creator id=\"creator\">Scanner</dc:creator>"));
    assert!(opf.contains("<meta property=\"rendition:layout\">pre-paginated</meta>"));
    assert!(opf.contains("properties=\"cover-image\""));
    let page = read_zip_entry(&mut archive, "OEBPS/text/page-0001.xhtml");
    assert!(page.contains("name=\"viewport\" content=\"width=4, height=6\""));
    assert!(page.contains("../images/page-0001.png"));

    // The same PDF with an image that does not cover the page falls back to OCR.
    let partial = image_pdf(&[PdfImagePage {
        filter: "FlateDecode",
        color_space: "DeviceRGB",
        width,
        height,
        image: &compressed,
        matrix: "2 0 0 3 0 0",
    }]);
    fs::write(&cfg.input_pdf, &partial).expect("partial PDF should be written");
    let error = convert_pdf_to_epub(&cfg).expect_err("partial image page should use OCR fallback");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("API key"));

    // A DCTDecode JPEG full-page scan also works locally.
    let jpeg = BASE64
        .decode("/9j//gAPTGF2YzYzLjEuMTAyAP/bAEMACAQEBAQEBQUFBQUFBgYGBgYGBgYGBgYGBgcHBwgICAcHBwYGBwcICAgICQkJCAgICAkJCgoKDAwLCw4ODhERFP/EAFUAAQEAAAAAAAAAAAAAAAAAAAACAQEAAAAAAAAAAAAAAAAAAAAAEAACAgIDAQEAAAAAAAAAAAADAgQBBhMSBREHIREBAAAAAAAAAAAAAAAAAAAAAP/AABEIAAwACAMBEgACEgADEgD/2gAMAwEAAhEDEQA/AGJJA+VYO/fnBzlv5B6cFxyHHJ7QwSvGGehkDxjrqcslrMK9I3od2S0W7+mxRmz/ABDqn/YUTHxzo4eAq1yJ0+UKSTnQ6I2wcKMvFntF1+rVWzegH//Z")
        .expect("JPEG fixture should decode");
    let dct = image_pdf(&[PdfImagePage {
        filter: "DCTDecode",
        color_space: "DeviceRGB",
        width: 8,
        height: 12,
        image: &jpeg,
        matrix: "8 0 0 12 0 0",
    }]);
    fs::write(&cfg.input_pdf, &dct).expect("DCT PDF should be written");
    let summary = convert_pdf_to_epub(&cfg).expect("DCT PDF comic should convert locally");
    assert_eq!(summary.images, 1);
    let mut archive = ZipArchive::new(File::open(&output_epub).expect("EPUB should exist"))
        .expect("EPUB should be readable");
    let page = read_zip_entry(&mut archive, "OEBPS/text/page-0001.xhtml");
    assert!(page.contains("name=\"viewport\" content=\"width=8, height=12\""));
    assert!(page.contains("../images/page-0001.jpg"));
}

#[test]
fn pdf_comic_rejects_overlaid_painting_layers_rotation_and_forms() {
    let workspace = TestWorkspace::new("pdf-comic-overlays");
    let input_pdf = workspace.path("input/comic.pdf");
    let output_epub = workspace.path("output/comic.epub");
    fs::create_dir_all(input_pdf.parent().expect("input parent should exist"))
        .expect("input directory should be created");

    let image = "q 4 0 0 6 0 0 cm /Im0 Do Q\n";
    let lettered = format!(
        "{image}q 1 1 1 rg 0 0 2 2 re f 0 0 0 RG 1 w 0 0 2 2 re S Q\nBT 1 1 Td (WORD) Tj ET\n"
    );
    let layers = format!("{image}q 2 0 0 2 1 1 cm /Im1 Do Q\n");
    let turned = "q -4 0 0 -6 4 6 cm /Im0 Do Q\n".to_string();
    let form = format!("{image}/Fm0 Do\n");
    let second_image = b"<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length 0 >>\nstream\n\nendstream";
    let form_stream =
        b"<< /Type /XObject /Subtype /Form /BBox [0 0 4 6] /Length 0 >>\nstream\n\nendstream";

    let cases = [
        PdfFixture {
            content: &lettered,
            image_extra: "",
            resources_extra: "",
            page_extra: "",
            extra_bodies: &[],
        },
        PdfFixture {
            content: &layers,
            image_extra: "",
            resources_extra: " /Im1 6 0 R",
            page_extra: "",
            extra_bodies: &[(6, second_image)],
        },
        PdfFixture {
            content: &turned,
            image_extra: "",
            resources_extra: "",
            page_extra: "",
            extra_bodies: &[],
        },
        PdfFixture {
            content: &form,
            image_extra: "",
            resources_extra: " /Fm0 6 0 R",
            page_extra: "",
            extra_bodies: &[(6, form_stream)],
        },
    ];

    let mut cfg = fixture_config(input_pdf, output_epub, workspace.path("cache"));
    cfg.comic_mode = true;
    cfg.no_cache = true;
    cfg.api_key = None;
    for (index, fixture) in cases.iter().enumerate() {
        fs::write(&cfg.input_pdf, pdf_fixture(fixture)).expect("fixture PDF should be written");
        let error = match convert_pdf_to_epub(&cfg) {
            Ok(_) => panic!("case {index} must use the OCR fallback"),
            Err(error) => error,
        };
        assert_eq!(error.kind, ErrorKind::BadArgs);
        assert!(
            error.message.contains("API key"),
            "case {index} did not reach OCR fallback: {}",
            error.message
        );
    }
}

#[test]
fn pdf_comic_allows_covered_paint_white_background_and_hidden_text() {
    let workspace = TestWorkspace::new("pdf-comic-scan-content");
    let input_pdf = workspace.path("input/scan.pdf");
    let output_epub = workspace.path("output/scan.epub");
    fs::create_dir_all(input_pdf.parent().expect("input parent should exist"))
        .expect("input directory should be created");

    let content = "0 0 0 rg 0 0 1 1 re f 1 1 1 rg 0 0 4 6 re f\nq 4 0 0 6 0 0 cm /Im0 Do Q\nBT 3 Tr /F1 12 Tf 1 1 Td (SCAN) Tj ET\n";
    let fixture = PdfFixture {
        content,
        image_extra: "",
        resources_extra: "",
        page_extra: "",
        extra_bodies: &[],
    };
    fs::write(&input_pdf, pdf_fixture(&fixture)).expect("fixture PDF should be written");
    let mut cfg = fixture_config(input_pdf, output_epub, workspace.path("cache"));
    cfg.comic_mode = true;
    cfg.no_cache = true;
    cfg.api_key = None;
    let summary = convert_pdf_to_epub(&cfg).expect("clean scan should convert locally");
    assert_eq!(summary.pages_processed, 1);
    assert_eq!(summary.images, 1);
}

#[test]
fn pdf_comic_rejects_inverted_decode_and_visible_annotations() {
    let workspace = TestWorkspace::new("pdf-comic-decode-annots");
    let input_pdf = workspace.path("input/comic.pdf");
    let output_epub = workspace.path("output/comic.epub");
    fs::create_dir_all(input_pdf.parent().expect("input parent should exist"))
        .expect("input directory should be created");
    let image = "q 4 0 0 6 0 0 cm /Im0 Do Q\n";
    let appearance =
        b"<< /Type /XObject /Subtype /Form /BBox [0 0 4 6] /Length 0 >>\nstream\n\nendstream";
    let visible_annotation =
        b"<< /Type /Annot /Subtype /Square /Rect [0 0 4 6] /F 0 /AP << /N 7 0 R >> >>";
    let hidden_annotation =
        b"<< /Type /Annot /Subtype /Square /Rect [0 0 4 6] /F 2 /AP << /N 7 0 R >> >>";

    let mut cfg = fixture_config(input_pdf, output_epub, workspace.path("cache"));
    cfg.comic_mode = true;
    cfg.no_cache = true;
    cfg.api_key = None;

    let inverted = PdfFixture {
        content: image,
        image_extra: " /Decode [1 0 1 0 1 0]",
        resources_extra: "",
        page_extra: "",
        extra_bodies: &[],
    };
    fs::write(&cfg.input_pdf, pdf_fixture(&inverted)).expect("fixture PDF should be written");
    let error = convert_pdf_to_epub(&cfg).expect_err("inverted Decode must use OCR fallback");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("API key"));

    let visible = PdfFixture {
        content: image,
        image_extra: "",
        resources_extra: "",
        page_extra: " /Annots [6 0 R]",
        extra_bodies: &[(6, visible_annotation), (7, appearance)],
    };
    fs::write(&cfg.input_pdf, pdf_fixture(&visible)).expect("fixture PDF should be written");
    let error = convert_pdf_to_epub(&cfg).expect_err("visible annotation must use OCR fallback");
    assert_eq!(error.kind, ErrorKind::BadArgs);
    assert!(error.message.contains("API key"));

    let hidden = PdfFixture {
        content: image,
        image_extra: "",
        resources_extra: "",
        page_extra: " /Annots [6 0 R]",
        extra_bodies: &[(6, hidden_annotation), (7, appearance)],
    };
    fs::write(&cfg.input_pdf, pdf_fixture(&hidden)).expect("fixture PDF should be written");
    let summary = convert_pdf_to_epub(&cfg).expect("hidden annotation should stay local");
    assert_eq!(summary.images, 1);
}

struct PdfFixture<'a> {
    content: &'a str,
    image_extra: &'a str,
    resources_extra: &'a str,
    page_extra: &'a str,
    extra_bodies: &'a [(usize, &'a [u8])],
}

fn pdf_fixture(fixture: &PdfFixture<'_>) -> Vec<u8> {
    let width = 4_u32;
    let height = 6_u32;
    let mut pixels = Vec::new();
    for y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(&[(x * 60) as u8, (y * 40) as u8, 120]);
        }
    }
    let compressed = zlib_stored(&pixels);
    let mut bodies = std::collections::BTreeMap::<usize, Vec<u8>>::new();
    bodies.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    bodies.insert(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec());
    bodies.insert(
        3,
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Resources << /XObject << /Im0 5 0 R{} >> >>{} /Contents 4 0 R >>",
            fixture.resources_extra, fixture.page_extra
        )
        .into_bytes(),
    );
    bodies.insert(
        4,
        format!(
            "<< /Length {} >>\nstream\n{}endstream",
            fixture.content.len(),
            fixture.content
        )
        .into_bytes(),
    );
    let image_header = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode{} /Length {} >>\nstream\n",
        fixture.image_extra,
        compressed.len()
    );
    let mut image_body = image_header.into_bytes();
    image_body.extend_from_slice(&compressed);
    image_body.extend_from_slice(b"\nendstream");
    bodies.insert(5, image_body);
    for (id, body) in fixture.extra_bodies {
        bodies.insert(*id, body.to_vec());
    }
    let info_id = bodies.keys().max().copied().unwrap_or(5) + 1;
    bodies.insert(info_id, b"<< /Title (Test Comic) >>".to_vec());

    let mut output = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for id in 1..=info_id {
        offsets.push(output.len());
        output.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        output.extend_from_slice(&bodies[&id]);
        output.extend_from_slice(b"\nendobj\n");
    }
    let xref = output.len();
    output.extend_from_slice(format!("xref\n0 {}\n", info_id + 1).as_bytes());
    output.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        output.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    output.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info {info_id} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            info_id + 1
        )
        .as_bytes(),
    );
    output
}

struct PdfImagePage<'a> {
    filter: &'a str,
    color_space: &'a str,
    width: u32,
    height: u32,
    image: &'a [u8],
    matrix: &'a str,
}

fn image_pdf(pages: &[PdfImagePage<'_>]) -> Vec<u8> {
    let page_count = pages.len();
    let mut bodies = std::collections::BTreeMap::<usize, Vec<u8>>::new();
    let mut page_ids = Vec::new();
    for (index, page) in pages.iter().enumerate() {
        let PdfImagePage {
            filter,
            color_space,
            width,
            height,
            image,
            matrix,
        } = page;
        let page_id = 3 + index * 3;
        let content_id = page_id + 1;
        let image_id = page_id + 2;
        page_ids.push(page_id);

        let content = format!("q {matrix} cm /Im0 Do Q\n");
        bodies.insert(
            content_id,
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            )
            .into_bytes(),
        );
        let image_header = format!(
            "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /{color_space} /BitsPerComponent 8 /Filter /{filter} /Length {} >>\nstream\n",
            image.len()
        );
        let mut image_body = image_header.into_bytes();
        image_body.extend_from_slice(image);
        image_body.extend_from_slice(b"\nendstream");
        bodies.insert(image_id, image_body);
        bodies.insert(
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Resources << /XObject << /Im0 {image_id} 0 R >> >> /Contents {content_id} 0 R >>"
            )
            .into_bytes(),
        );
    }
    let kids = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    bodies.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    bodies.insert(
        2,
        format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>").into_bytes(),
    );
    let info_id = 3 + page_count * 3;
    bodies.insert(
        info_id,
        b"<< /Title (Scanned Comic) /Author (Scanner) >>".to_vec(),
    );

    let mut output = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for id in 1..=info_id {
        offsets.push(output.len());
        output.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        output.extend_from_slice(&bodies[&id]);
        output.extend_from_slice(b"\nendobj\n");
    }
    let xref = output.len();
    output.extend_from_slice(format!("xref\n0 {}\n", info_id + 1).as_bytes());
    output.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        output.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    output.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info {info_id} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            info_id + 1
        )
        .as_bytes(),
    );
    output
}

fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut output = vec![0x78, 0x01];
    let chunks = data.chunks(65_535).collect::<Vec<_>>();
    for (index, chunk) in chunks.iter().enumerate() {
        let last = index + 1 == chunks.len();
        output.push(if last { 0x01 } else { 0x00 });
        let length = chunk.len() as u16;
        output.extend_from_slice(&length.to_le_bytes());
        output.extend_from_slice(&(!length).to_le_bytes());
        output.extend_from_slice(chunk);
    }
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for byte in data {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    output.extend_from_slice(&((b << 16) | a).to_be_bytes());
    output
}

fn fixture_config(input_pdf: PathBuf, output_epub: PathBuf, cache_dir: PathBuf) -> ConvertConfig {
    ConvertConfig {
        input_pdf,
        output_epub,
        api_key: None,
        provider: baegun_core::OcrBackend::Mistral,
        model: "mistral-ocr-latest".to_string(),
        pages: None,
        title: None,
        author: None,
        language: String::new(),
        publisher: None,
        table_format: TableFormat::Html,
        extract_header: true,
        extract_footer: true,
        include_images: true,
        comic_mode: false,
        cache_dir,
        no_cache: false,
        validate: false,
        epubcheck_bin: "epubcheck".to_string(),
        epubcheck_timeout_secs: 120,
        keep_remote_file: false,
        fail_on_warn: false,
        debug_dir: None,
        quiet: true,
        verbose: false,
    }
}

fn seed_cache_from_fixture(cfg: &ConvertConfig, pdf_bytes: &[u8]) {
    let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("ocr_payload_sample.json");
    let fixture_json = fs::read_to_string(&fixture_path).unwrap_or_else(|error| {
        panic!(
            "failed reading fixture '{}': {error}",
            fixture_path.display()
        )
    });

    seed_cache_json(cfg, pdf_bytes, &fixture_json);
}

fn seed_cache_json(cfg: &ConvertConfig, pdf_bytes: &[u8], fixture_json: &str) {
    let cache_key = compute_cache_key(cfg, pdf_bytes);
    let cache_path = cfg.cache_dir.join(format!("{cache_key}.ocr.json"));

    fs::create_dir_all(&cfg.cache_dir).expect("cache directory should be created");
    fs::write(&cache_path, fixture_json).unwrap_or_else(|error| {
        panic!(
            "failed writing cache fixture '{}': {error}",
            cache_path.display()
        )
    });
}

fn compute_cache_key(cfg: &ConvertConfig, pdf_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(pdf_bytes);
    hasher.update(cfg.provider.as_str().as_bytes());
    hasher.update(cfg.model.as_bytes());
    hasher.update(cfg.table_format.as_str().as_bytes());
    hasher.update(if cfg.extract_header { b"1" } else { b"0" });
    hasher.update(if cfg.extract_footer { b"1" } else { b"0" });
    hasher.update(b"1");
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    format!("{:x}", hasher.finalize())
}

fn zip_entry_names(archive: &mut ZipArchive<File>) -> Vec<String> {
    let mut names = Vec::new();
    for index in 0..archive.len() {
        let file = archive
            .by_index(index)
            .expect("zip entry should be addressable by index");
        names.push(file.name().to_string());
    }
    names
}

fn read_zip_entry(archive: &mut ZipArchive<File>, path: &str) -> String {
    let mut file = archive
        .by_name(path)
        .unwrap_or_else(|error| panic!("missing zip entry '{path}': {error}"));
    let mut content = String::new();
    file.read_to_string(&mut content)
        .unwrap_or_else(|error| panic!("failed reading zip entry '{path}': {error}"));
    content
}

fn write_cbz(path: &PathBuf, entries: &[(&str, &[u8])]) {
    let file = File::create(path).expect("CBZ should be created");
    let mut zip = ZipWriter::new(file);
    for (name, bytes) in entries {
        zip.start_file(
            *name,
            FileOptions::default().compression_method(CompressionMethod::Deflated),
        )
        .expect("CBZ entry should start");
        zip.write_all(bytes).expect("CBZ entry should be written");
    }
    zip.finish().expect("CBZ should finish");
}

fn png_with_text(key: &str, value: &str) -> Vec<u8> {
    let mut output = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1_u32.to_be_bytes());
    ihdr.extend_from_slice(&1_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
    append_png_chunk(&mut output, b"IHDR", &ihdr);
    // One unfiltered grayscale pixel in a no-compression zlib block.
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
