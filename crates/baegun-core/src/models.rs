use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TableFormat {
    #[default]
    Html,
    Markdown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SourceFormat {
    Pdf,
    Cbz,
}

impl TableFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Markdown => "markdown",
        }
    }
}

impl FromStr for TableFormat {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "html" => Ok(Self::Html),
            "markdown" => Ok(Self::Markdown),
            other => Err(format!(
                "Unsupported table format '{other}'. Expected one of: html, markdown"
            )),
        }
    }
}

/// Selects which OCR backend produces the PDF document payload.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OcrBackend {
    /// Mistral hosted OCR API (`POST /v1/ocr`).
    #[default]
    Mistral,
    /// LlamaCloud Parsing API (`POST /api/v2/parse/upload`).
    LlamaParse,
}

impl OcrBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mistral => "mistral",
            Self::LlamaParse => "llamaparse",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Mistral => "Mistral",
            Self::LlamaParse => "LlamaParse",
        }
    }

    /// Environment variable consulted for this backend's API key when `--api-key`
    /// is not passed explicitly.
    pub const fn api_key_env(self) -> &'static str {
        match self {
            Self::Mistral => "MISTRAL_API_KEY",
            Self::LlamaParse => "LLAMA_CLOUD_API_KEY",
        }
    }
}

impl fmt::Display for OcrBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for OcrBackend {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "mistral" => Ok(Self::Mistral),
            "llamaparse" | "llama-parse" | "llama_parse" => Ok(Self::LlamaParse),
            other => Err(format!(
                "Unsupported OCR provider '{other}'. Expected one of: mistral, llamaparse"
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConvertConfig {
    pub input_pdf: PathBuf,
    pub output_epub: PathBuf,
    pub api_key: Option<String>,
    pub provider: OcrBackend,
    pub model: String,
    pub pages: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub language: String,
    pub publisher: Option<String>,
    pub table_format: TableFormat,
    pub extract_header: bool,
    pub extract_footer: bool,
    pub include_images: bool,
    pub comic_mode: bool,
    pub cache_dir: PathBuf,
    pub no_cache: bool,
    pub validate: bool,
    pub epubcheck_bin: String,
    pub epubcheck_timeout_secs: u64,
    pub keep_remote_file: bool,
    pub fail_on_warn: bool,
    pub debug_dir: Option<PathBuf>,
    pub quiet: bool,
    pub verbose: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MistralOcrResponse {
    #[serde(default)]
    pub pages: Vec<OcrPage>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub usage_info: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BookMetadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub language: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub subjects: Vec<String>,
    #[serde(default)]
    pub year: Option<String>,
    #[serde(default)]
    pub isbn: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrPage {
    pub index: usize,
    #[serde(default)]
    pub markdown: String,
    #[serde(default)]
    pub images: Vec<OcrImage>,
    #[serde(default)]
    pub tables: Vec<OcrTable>,
    #[serde(default)]
    pub hyperlinks: Vec<Value>,
    #[serde(default)]
    pub header: Option<String>,
    #[serde(default)]
    pub footer: Option<String>,
    #[serde(default)]
    pub dimensions: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrImage {
    pub id: String,
    #[serde(default)]
    pub image_base64: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OcrTable {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub html: Option<String>,
    #[serde(default)]
    pub markdown: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Default)]
pub struct BookExtras {
    pub series: Option<BookSeries>,
    pub contributors: Vec<BookContributor>,
    pub date: Option<String>,
    pub source_url: Option<String>,
    pub identifiers: Vec<String>,
    /// Per-chapter section labels for fixed-layout books (folder names).
    pub page_groups: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct BookSeries {
    pub name: String,
    pub position: Option<String>,
    pub volume: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BookContributor {
    pub name: String,
    pub role: &'static str,
}

#[derive(Debug, Clone)]
pub struct RenderedBook {
    pub title: String,
    pub author: Option<String>,
    pub language: String,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub subjects: Vec<String>,
    pub year: Option<String>,
    pub isbn: Option<String>,
    pub source_hash: String,
    pub chapters: Vec<RenderedChapter>,
    pub images: Vec<ImageAsset>,
    pub cover_image: Option<String>,
    pub fixed_layout: bool,
    pub page_progression_direction: PageProgressionDirection,
    pub warnings: Vec<String>,
    pub extras: BookExtras,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageProgressionDirection {
    LeftToRight,
    RightToLeft,
}

impl PageProgressionDirection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LeftToRight => "ltr",
            Self::RightToLeft => "rtl",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RenderedChapter {
    pub id: String,
    pub title: String,
    pub file_name: String,
    pub markdown: String,
    pub xhtml: String,
}

#[derive(Debug, Clone)]
pub enum ImageBytes {
    Memory(Vec<u8>),
    Spooled {
        file: Arc<tempfile::NamedTempFile>,
        offset: u64,
        length: u64,
    },
}

#[derive(Debug, Clone)]
pub struct ImageAsset {
    pub file_name: String,
    pub media_type: String,
    pub bytes: ImageBytes,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationResult {
    pub warnings: usize,
    pub errors: usize,
    pub passed: bool,
    pub raw_output: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RemoteCleanupStatus {
    #[default]
    NotUploaded,
    Kept,
    Deleted,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteCleanup {
    pub status: RemoteCleanupStatus,
    pub file_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConvertSummary {
    pub output_path: PathBuf,
    pub remote_cleanup: RemoteCleanup,
    pub pages_processed: usize,
    pub chapters: usize,
    pub images: usize,
    pub cache_hit: bool,
    pub warnings: Vec<String>,
    pub validation: Option<ValidationResult>,
    pub title: String,
    pub author: Option<String>,
    pub language: String,
    pub publisher: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConvertStage {
    ReadingInput,
    Ocr,
    Normalize,
    PackageEpub,
    Validate,
    Complete,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConvertProgress {
    pub stage: ConvertStage,
    pub step: usize,
    pub total_steps: usize,
    pub message: String,
    pub cache_hit: Option<bool>,
}
