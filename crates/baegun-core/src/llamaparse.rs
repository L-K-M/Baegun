//! LlamaParse hosted parsing backend (LlamaCloud Parsing v2 API).
//!
//! Flow: upload the PDF and start a job (`POST /api/v2/parse/upload`), poll the
//! job until a terminal status (`GET /api/v2/parse/{job_id}`), fetch per-page
//! markdown and embedded images (`?expand=markdown,items`), map them onto the
//! canonical OCR payload, and delete the job (`DELETE /api/v2/parse/{job_id}`)
//! unless `keep_remote_file` is set.

use crate::cancel::{cancelled_error, check_cancel, sleep_interruptible, CancelToken};
use crate::errors::{BaegunError, Result};
use crate::mistral::append_cleanup_messages;
use crate::models::{
    ConvertConfig, MistralOcrResponse, OcrImage, OcrPage, RemoteCleanup, RemoteCleanupStatus,
    TableFormat,
};
use crate::provider::OcrOutcome;
use crate::remote;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use reqwest::blocking::{multipart, Client};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::env;
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_BASE_URL: &str = "https://api.cloud.llamaindex.ai/api/v2/parse";
const BASE_URL_ENV: &str = "LLAMA_CLOUD_BASE_URL";
const DEFAULT_TIER: &str = "cost_effective";
const DEFAULT_VERSION: &str = "latest";
/// Overall budget for a parse job to reach a terminal status.
const POLL_BUDGET: Duration = Duration::from_secs(600);
const DELETE_MAX_ATTEMPTS: u32 = 3;
const PENDING_RETRIES_PER_RUN: usize = 5;
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

pub(crate) struct LlamaParseProvider;

impl crate::provider::OcrProvider for LlamaParseProvider {
    fn run(
        &self,
        cfg: &ConvertConfig,
        pdf_bytes: &[u8],
        source_filename: &str,
        cancel: &CancelToken,
    ) -> Result<OcrOutcome> {
        run_llamaparse(cfg, pdf_bytes, source_filename, cancel)
    }
}

#[derive(Debug, Deserialize)]
struct UploadJobResponse {
    id: String,
}

#[derive(Debug, Default, Deserialize)]
struct JobState {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    error_message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StatusResponse {
    #[serde(default)]
    job: Option<JobState>,
}

#[derive(Debug, Default, Deserialize)]
struct ParsingResult {
    #[serde(default)]
    job: Option<JobState>,
    #[serde(default)]
    markdown: Option<MarkdownPages>,
    #[serde(default)]
    items: Option<ItemPages>,
}

#[derive(Debug, Default, Deserialize)]
struct MarkdownPages {
    #[serde(default)]
    pages: Vec<MarkdownPage>,
}

#[derive(Debug, Deserialize)]
struct MarkdownPage {
    #[serde(default)]
    page_number: Option<i64>,
    #[serde(default = "default_true")]
    success: bool,
    #[serde(default)]
    markdown: String,
    #[serde(default)]
    header: Option<String>,
    #[serde(default)]
    footer: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ItemPages {
    #[serde(default)]
    pages: Vec<ItemPage>,
}

#[derive(Debug, Default, Deserialize)]
struct ItemPage {
    #[serde(default)]
    page_number: Option<i64>,
    #[serde(default)]
    items: Vec<ParseItem>,
}

#[derive(Debug, Default, Deserialize)]
struct ParseItem {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    items: Vec<ParseItem>,
}

fn default_true() -> bool {
    true
}

struct ImageRef {
    page_number: i64,
    url: String,
}

fn run_llamaparse(
    cfg: &ConvertConfig,
    pdf_bytes: &[u8],
    source_filename: &str,
    cancel: &CancelToken,
) -> Result<OcrOutcome> {
    let api_key = cfg.api_key.as_deref().ok_or_else(|| {
        BaegunError::bad_args("Missing API key. Pass --api-key or set LLAMA_CLOUD_API_KEY.")
    })?;
    check_cancel(cancel)?;

    let client = Client::builder()
        .timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| BaegunError::api(format!("Failed creating HTTP client: {error}")))?;

    let base_url = base_url();
    let mut warnings = Vec::new();
    if !cfg.keep_remote_file {
        retry_pending_cleanup(
            &client,
            &base_url,
            api_key,
            &cfg.cache_dir,
            cancel,
            &mut warnings,
        );
    }

    let job_id = match upload_pdf(&client, &base_url, api_key, cfg, pdf_bytes, source_filename) {
        Ok(job_id) => job_id,
        Err(error) => return Err(append_cleanup_messages(error, &warnings)),
    };
    if !remote::is_valid_remote_file_id(&job_id) {
        // Do not use an untrusted identifier in a request path.
        let error = BaegunError::api("LlamaParse returned an invalid job identifier.");
        return Err(append_cleanup_messages(error, &warnings));
    }

    let parsed = if cancel.is_cancelled() {
        Err(cancelled_error())
    } else {
        parse_job(&client, &base_url, api_key, cfg, &job_id, cancel)
    };

    if parsed.is_err() && !cfg.keep_remote_file {
        // A running job must be stopped before the API accepts deletion.
        let _ = client
            .post(format!("{base_url}/{job_id}/cancel"))
            .bearer_auth(api_key)
            .send();
    }

    let cleanup = if cfg.keep_remote_file {
        RemoteCleanup {
            status: RemoteCleanupStatus::Kept,
            file_id: Some(job_id.clone()),
        }
    } else {
        let status = match delete_job_with_retries(&client, &base_url, api_key, &job_id) {
            Ok(()) => RemoteCleanupStatus::Deleted,
            Err(error) => {
                warnings.push(format!(
                    "The uploaded PDF is still on the LlamaParse service; Baegun will try to delete it again on the next online conversion. Job id: {job_id}. Details: {}",
                    error.message.trim_end_matches('.')
                ));
                if let Err(store_error) = remote::record_pending_cleanup_for(
                    crate::models::OcrBackend::LlamaParse,
                    &cfg.cache_dir,
                    &job_id,
                ) {
                    warnings.push(format!(
                        "The pending deletion could not be saved for a later retry: {}",
                        store_error.message
                    ));
                }
                RemoteCleanupStatus::Failed
            }
        };
        RemoteCleanup {
            status,
            file_id: Some(job_id.clone()),
        }
    };

    let (pages, map_warnings) =
        parsed.map_err(|error| append_cleanup_messages(error, &warnings))?;
    warnings.extend(map_warnings);
    if pages.is_empty() {
        return Err(append_cleanup_messages(
            BaegunError::ocr_schema("LlamaParse result contains no readable pages."),
            &warnings,
        ));
    }

    Ok(OcrOutcome {
        payload: MistralOcrResponse {
            pages,
            model: Some("llamaparse".to_string()),
            usage_info: None,
        },
        cleanup,
        warnings,
    })
}

fn parse_job(
    client: &Client,
    base_url: &str,
    api_key: &str,
    cfg: &ConvertConfig,
    job_id: &str,
    cancel: &CancelToken,
) -> Result<(Vec<OcrPage>, Vec<String>)> {
    wait_for_completion(client, base_url, api_key, job_id, cancel)?;
    check_cancel(cancel)?;
    let result = fetch_result(client, base_url, api_key, job_id)?;
    check_cancel(cancel)?;
    let (mut pages, image_refs, mut warnings) = map_result(result);
    for page in &mut pages {
        if !cfg.extract_header {
            page.header = None;
        }
        if !cfg.extract_footer {
            page.footer = None;
        }
    }
    hydrate_images(client, cfg, cancel, &image_refs, &mut pages, &mut warnings)?;
    Ok((pages, warnings))
}

/// Base URL for the LlamaCloud parsing API, overridable for the EU region.
fn base_url() -> String {
    env::var(BASE_URL_ENV)
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
}

fn build_configuration(cfg: &ConvertConfig) -> Value {
    let mut configuration = json!({
        "tier": DEFAULT_TIER,
        "version": DEFAULT_VERSION,
        "disable_cache": cfg.no_cache,
        "output_options": {
            "images_to_save": ["embedded"],
            "markdown": {
                "tables": {
                    "output_tables_as_markdown": cfg.table_format == TableFormat::Markdown,
                },
            },
        },
    });
    if let Some(pages) = cfg.pages.as_deref() {
        configuration["page_ranges"] = json!({ "target_pages": pages });
    }
    if !cfg.language.trim().is_empty() {
        configuration["processing_options"] = json!({
            "ocr_parameters": { "languages": [cfg.language] },
        });
    }
    configuration
}

fn upload_pdf(
    client: &Client,
    base_url: &str,
    api_key: &str,
    cfg: &ConvertConfig,
    pdf_bytes: &[u8],
    source_filename: &str,
) -> Result<String> {
    let part = multipart::Part::bytes(pdf_bytes.to_vec())
        .file_name(source_filename.to_owned())
        .mime_str("application/pdf")
        .map_err(|error| BaegunError::api(format!("Failed preparing PDF upload body: {error}")))?;
    let form = multipart::Form::new()
        .part("file", part)
        .text("configuration", build_configuration(cfg).to_string());

    let response = client
        .post(format!("{base_url}/upload"))
        .bearer_auth(api_key)
        .multipart(form)
        .send()
        .map_err(|error| {
            BaegunError::api(format!("Failed uploading PDF to LlamaParse: {error}"))
        })?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().unwrap_or_default();
        return Err(api_status_error("LlamaParse upload failed", status, &body));
    }

    let upload = response.json::<UploadJobResponse>().map_err(|error| {
        BaegunError::api(format!(
            "Failed parsing LlamaParse upload response: {error}"
        ))
    })?;
    Ok(upload.id)
}

fn wait_for_completion(
    client: &Client,
    base_url: &str,
    api_key: &str,
    job_id: &str,
    cancel: &CancelToken,
) -> Result<()> {
    let status_url = format!("{base_url}/{job_id}");
    let started = Instant::now();
    let mut delay = Duration::from_millis(1500);

    loop {
        check_cancel(cancel)?;
        let outcome = client.get(&status_url).bearer_auth(api_key).send();

        match outcome {
            Ok(response) if response.status().is_success() => {
                let job = response
                    .json::<StatusResponse>()
                    .ok()
                    .and_then(|body| body.job)
                    .unwrap_or_default();
                let status = job.status.unwrap_or_default().to_ascii_uppercase();

                match status.as_str() {
                    "COMPLETED" => return Ok(()),
                    "FAILED" => {
                        let detail = job
                            .error_message
                            .filter(|message| !message.trim().is_empty())
                            .unwrap_or_else(|| "no error message".to_string());
                        return Err(BaegunError::api(format!(
                            "LlamaParse job {job_id} failed: {detail}"
                        )));
                    }
                    "CANCELLED" | "CANCELED" => {
                        return Err(BaegunError::api(format!(
                            "LlamaParse job {job_id} was cancelled."
                        )));
                    }
                    // PENDING / RUNNING / unknown: keep polling.
                    _ => {}
                }
            }
            Ok(response) => {
                let status = response.status();
                if !is_retryable_status(status) {
                    let body = response.text().unwrap_or_default();
                    return Err(api_status_error(
                        "LlamaParse status check failed",
                        status,
                        &body,
                    ));
                }
            }
            // Transient network error: retry until the budget runs out.
            Err(_) => {}
        }

        if started.elapsed() >= POLL_BUDGET {
            return Err(BaegunError::api(format!(
                "LlamaParse job {job_id} did not complete within {}s.",
                POLL_BUDGET.as_secs()
            )));
        }

        if !sleep_interruptible(delay.min(Duration::from_secs(5)), cancel) {
            return Err(cancelled_error());
        }
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

fn fetch_result(
    client: &Client,
    base_url: &str,
    api_key: &str,
    job_id: &str,
) -> Result<ParsingResult> {
    let response = client
        .get(format!("{base_url}/{job_id}"))
        .query(&[("expand", "markdown,items")])
        .bearer_auth(api_key)
        .send()
        .map_err(|error| BaegunError::api(format!("Failed fetching LlamaParse result: {error}")))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().unwrap_or_default();
        return Err(api_status_error(
            "LlamaParse result fetch failed",
            status,
            &body,
        ));
    }

    let result = response.json::<ParsingResult>().map_err(|error| {
        BaegunError::ocr_schema(format!("Failed parsing LlamaParse result payload: {error}"))
    })?;
    if let Some(job) = &result.job {
        let status = job
            .status
            .as_deref()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if status != "COMPLETED" {
            let detail = job
                .error_message
                .as_deref()
                .filter(|message| !message.trim().is_empty())
                .unwrap_or("no error message");
            return Err(BaegunError::api(format!(
                "LlamaParse job did not complete successfully (status {status}): {detail}"
            )));
        }
    }
    Ok(result)
}

fn map_result(result: ParsingResult) -> (Vec<OcrPage>, Vec<ImageRef>, Vec<String>) {
    let image_items = collect_image_items(result.items);
    let mut pages = Vec::new();
    let mut image_refs = Vec::new();
    let mut warnings = Vec::new();

    for (ordinal, page) in result
        .markdown
        .map(|markdown| markdown.pages)
        .unwrap_or_default()
        .into_iter()
        .enumerate()
    {
        let page_number = page.page_number.unwrap_or((ordinal + 1) as i64);
        if page_number < 1 {
            warnings.push(format!(
                "LlamaParse returned an invalid page number; page {} was skipped.",
                ordinal + 1
            ));
            continue;
        }
        if !page.success {
            warnings.push(format!(
                "LlamaParse could not parse page {page_number}; the page is omitted."
            ));
            continue;
        }
        let index = (page_number - 1) as usize;
        for url in image_items.get(&page_number).into_iter().flatten() {
            image_refs.push(ImageRef {
                page_number,
                url: url.clone(),
            });
        }
        pages.push(OcrPage {
            index,
            markdown: page.markdown,
            images: Vec::new(),
            tables: Vec::new(),
            hyperlinks: Vec::new(),
            header: page.header,
            footer: page.footer,
            dimensions: None,
        });
    }

    (pages, image_refs, warnings)
}

fn collect_image_items(result: Option<ItemPages>) -> HashMap<i64, Vec<String>> {
    let mut images: HashMap<i64, Vec<String>> = HashMap::new();
    for (ordinal, page) in result
        .map(|items| items.pages)
        .unwrap_or_default()
        .into_iter()
        .enumerate()
    {
        let page_number = page.page_number.unwrap_or((ordinal + 1) as i64);
        let mut urls = Vec::new();
        let mut seen = HashSet::new();
        collect_item_urls(&page.items, &mut urls, &mut seen);
        if !urls.is_empty() {
            images.insert(page_number, urls);
        }
    }
    images
}

fn collect_item_urls(items: &[ParseItem], urls: &mut Vec<String>, seen: &mut HashSet<String>) {
    for item in items {
        if item.kind == "image" {
            if let Some(url) = item
                .url
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty())
            {
                if seen.insert(url.to_owned()) {
                    urls.push(url.to_owned());
                }
            }
        }
        collect_item_urls(&item.items, urls, seen);
    }
}

fn hydrate_images(
    client: &Client,
    cfg: &ConvertConfig,
    cancel: &CancelToken,
    image_refs: &[ImageRef],
    pages: &mut [OcrPage],
    warnings: &mut Vec<String>,
) -> Result<()> {
    let first_page = pages.iter().map(|page| page.index).min();
    let want_all = cfg.include_images || cfg.comic_mode;
    let mut failed = 0_usize;

    for page in pages.iter_mut() {
        let hydrate = want_all || Some(page.index) == first_page;
        if !hydrate {
            continue;
        }
        let page_number = (page.index + 1) as i64;
        for (image_index, image_ref) in image_refs
            .iter()
            .filter(|image| image.page_number == page_number)
            .enumerate()
        {
            check_cancel(cancel)?;
            let image_id = format!("llamaparse-p{}-{}", page_number, image_index);
            match fetch_image_bytes(client, &image_ref.url) {
                Ok(bytes) => {
                    page.markdown = page.markdown.replace(&image_ref.url, &image_id);
                    page.images.push(OcrImage {
                        id: image_id,
                        image_base64: Some(BASE64.encode(bytes)),
                        extra: HashMap::new(),
                    });
                }
                Err(_) => {
                    failed += 1;
                }
            }
        }
    }

    if failed > 0 {
        let picture = if failed == 1 { "image" } else { "images" };
        warnings.push(format!(
            "LlamaParse returned {failed} {picture} that could not be downloaded; {} omitted.",
            if failed == 1 { "it was" } else { "they were" }
        ));
    }
    Ok(())
}

fn fetch_image_bytes(client: &Client, image_url: &str) -> Result<Vec<u8>> {
    if !is_allowed_image_url(image_url) {
        return Err(BaegunError::api(
            "LlamaParse returned an image URL that is not a safe HTTPS URL.",
        ));
    }
    let response = client
        .get(image_url)
        .send()
        .map_err(|error| BaegunError::api(format!("Failed fetching LlamaParse image: {error}")))?;
    if !response.status().is_success() {
        return Err(BaegunError::api(format!(
            "LlamaParse image fetch failed ({})",
            response.status()
        )));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_IMAGE_BYTES as u64)
    {
        return Err(BaegunError::api("LlamaParse image is too large."));
    }
    let bytes = response
        .bytes()
        .map_err(|error| BaegunError::api(format!("Failed reading LlamaParse image: {error}")))?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return Err(BaegunError::api("LlamaParse image is empty or too large."));
    }
    Ok(bytes.to_vec())
}

fn is_allowed_image_url(image_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(image_url) else {
        return false;
    };
    if url.scheme() != "https" || url.host_str().is_none() {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let lowered = host.to_ascii_lowercase();
    if lowered == "localhost" || lowered.ends_with(".localhost") {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return !is_private_ip(ip);
    }
    true
}

fn is_private_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => {
            ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified()
        }
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
        }
    }
}

fn delete_job_with_retries(
    client: &Client,
    base_url: &str,
    api_key: &str,
    job_id: &str,
) -> Result<()> {
    let mut last_error = String::new();
    for attempt in 1..=DELETE_MAX_ATTEMPTS {
        match delete_job_once(client, base_url, api_key, job_id) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = error.message;
                if attempt < DELETE_MAX_ATTEMPTS {
                    thread::sleep(Duration::from_millis(250 * u64::from(attempt)));
                }
            }
        }
    }
    Err(BaegunError::api(last_error))
}

fn delete_job_once(client: &Client, base_url: &str, api_key: &str, job_id: &str) -> Result<()> {
    let response = client
        .delete(format!("{base_url}/{job_id}"))
        .bearer_auth(api_key)
        .send()
        .map_err(|error| BaegunError::api(format!("Failed deleting LlamaParse job: {error}")))?;
    let status = response.status();
    let body = response.text().unwrap_or_default();
    if !status.is_success() {
        return Err(api_status_error(
            "LlamaParse job deletion failed",
            status,
            &body,
        ));
    }
    if !delete_response_confirmed(&body, job_id) {
        return Err(BaegunError::api(
            "LlamaParse answered the delete request but did not confirm deletion.",
        ));
    }
    Ok(())
}

fn delete_response_confirmed(body: &str, job_id: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return true;
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => value.get("id").and_then(Value::as_str) == Some(job_id),
        Err(_) => false,
    }
}

fn retry_pending_cleanup(
    client: &Client,
    base_url: &str,
    api_key: &str,
    cache_dir: &std::path::Path,
    cancel: &CancelToken,
    warnings: &mut Vec<String>,
) {
    let pending =
        remote::load_pending_cleanup_for(crate::models::OcrBackend::LlamaParse, cache_dir);
    if pending.is_empty() {
        return;
    }
    let mut remaining = Vec::new();
    let mut attempted = 0_usize;
    for job_id in pending {
        if attempted >= PENDING_RETRIES_PER_RUN || check_cancel(cancel).is_err() {
            remaining.push(job_id);
            continue;
        }
        attempted += 1;
        match delete_job_with_retries(client, base_url, api_key, &job_id) {
            Ok(()) => {}
            Err(error) => {
                warnings.push(format!(
                    "A previously uploaded PDF is still on the LlamaParse service; Baegun will try to delete it again on the next online conversion. Job id: {job_id}. Details: {}",
                    error.message.trim_end_matches('.')
                ));
                remaining.push(job_id);
            }
        }
    }
    let _ = remote::save_pending_cleanup_for(
        crate::models::OcrBackend::LlamaParse,
        cache_dir,
        &remaining,
    );
}

fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

fn api_status_error(prefix: &str, status: StatusCode, body: &str) -> BaegunError {
    if status == StatusCode::UNAUTHORIZED {
        return BaegunError::api(format!(
            "{prefix} ({status}): The LlamaParse API key was rejected. Check the key, pass --api-key, or set LLAMA_CLOUD_API_KEY."
        ));
    }
    let message = decode_api_error_message(body);
    if message.is_empty() {
        BaegunError::api(format!("{prefix} ({status})"))
    } else {
        BaegunError::api(format!("{prefix} ({status}): {message}"))
    }
}

fn decode_api_error_message(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if let Some(detail) = value.get("detail") {
            if let Some(message) = detail.as_str().filter(|message| !message.trim().is_empty()) {
                return message.to_owned();
            }
            if let Some(items) = detail.as_array() {
                let messages = items
                    .iter()
                    .filter_map(|item| item.get("msg").and_then(Value::as_str))
                    .filter(|message| !message.trim().is_empty())
                    .collect::<Vec<_>>();
                if !messages.is_empty() {
                    return messages.join("; ");
                }
            }
        }
        for key in ["message", "error"] {
            if let Some(message) = value
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
            {
                return message.to_owned();
            }
        }
    }
    body.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::TableFormat;
    use std::path::PathBuf;

    fn test_config() -> ConvertConfig {
        ConvertConfig {
            input_pdf: PathBuf::from("in.pdf"),
            output_epub: PathBuf::from("out.epub"),
            api_key: None,
            provider: crate::models::OcrBackend::LlamaParse,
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
            cache_dir: PathBuf::from(".baegun-cache"),
            no_cache: false,
            validate: false,
            epubcheck_bin: "epubcheck".to_string(),
            epubcheck_timeout_secs: 120,
            keep_remote_file: false,
            fail_on_warn: false,
            debug_dir: None,
            quiet: false,
            verbose: false,
        }
    }

    #[test]
    fn maps_v2_markdown_and_image_items() {
        let result: ParsingResult = serde_json::from_str(
            r##"{
                "job": {"status": "COMPLETED"},
                "markdown": {"pages": [
                    {"page_number": 1, "success": true, "markdown": "# Title\n\n![](https://cdn.example.com/a.png)", "header": "H", "footer": "F"},
                    {"page_number": 2, "success": false, "error": "damaged"}
                ]},
                "items": {"pages": [
                    {"page_number": 1, "items": [
                        {"type": "image", "url": "https://cdn.example.com/a.png"},
                        {"type": "header", "items": [{"type": "image", "url": "https://cdn.example.com/b.png"}]}
                    ]}
                ]}
            }"##,
        )
        .expect("fixture should parse");

        let (pages, image_refs, warnings) = map_result(result);
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].index, 0);
        assert_eq!(
            pages[0].markdown,
            "# Title\n\n![](https://cdn.example.com/a.png)"
        );
        assert_eq!(pages[0].header.as_deref(), Some("H"));
        assert_eq!(pages[0].footer.as_deref(), Some("F"));
        assert_eq!(image_refs.len(), 2);
        assert_eq!(image_refs[0].page_number, 1);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("page 2"));
    }

    #[test]
    fn configuration_carries_page_ranges_language_and_cache_setting() {
        let mut cfg = test_config();
        cfg.pages = Some("1-10,20".to_string());
        cfg.language = "ja".to_string();
        cfg.no_cache = true;
        let configuration = build_configuration(&cfg);
        assert_eq!(configuration["tier"], "cost_effective");
        assert_eq!(configuration["version"], "latest");
        assert_eq!(configuration["disable_cache"], true);
        assert_eq!(configuration["page_ranges"]["target_pages"], "1-10,20");
        assert_eq!(
            configuration["processing_options"]["ocr_parameters"]["languages"][0],
            "ja"
        );
        assert_eq!(
            configuration["output_options"]["images_to_save"][0],
            "embedded"
        );
        assert_eq!(
            configuration["output_options"]["markdown"]["tables"]["output_tables_as_markdown"],
            false
        );
        cfg.table_format = TableFormat::Markdown;
        assert_eq!(
            build_configuration(&cfg)["output_options"]["markdown"]["tables"]
                ["output_tables_as_markdown"],
            true
        );
    }

    #[test]
    fn confirms_only_https_non_private_image_urls() {
        assert!(is_allowed_image_url("https://cdn.example.com/a.png"));
        assert!(!is_allowed_image_url("http://cdn.example.com/a.png"));
        assert!(!is_allowed_image_url("https://localhost/a.png"));
        assert!(!is_allowed_image_url("https://127.0.0.1/a.png"));
        assert!(!is_allowed_image_url(
            "https://169.254.169.254/latest/meta-data/"
        ));
        assert!(!is_allowed_image_url(
            "https://user:pass@cdn.example.com/a.png"
        ));
    }

    #[test]
    fn decodes_v2_validation_error_details() {
        assert_eq!(
            decode_api_error_message(
                r#"{"detail":[{"type":"value_error","msg":"Unsupported tier: invalid"}]}"#
            ),
            "Unsupported tier: invalid"
        );
        assert_eq!(
            decode_api_error_message(r#"{"detail":"bad file"}"#),
            "bad file"
        );
    }

    #[test]
    fn deletion_requires_matching_id_when_body_is_present() {
        assert!(delete_response_confirmed("", "job-1"));
        assert!(delete_response_confirmed(r#"{"id":"job-1"}"#, "job-1"));
        assert!(!delete_response_confirmed(r#"{"id":"job-2"}"#, "job-1"));
        assert!(!delete_response_confirmed("{}", "job-1"));
        assert!(!delete_response_confirmed("not json", "job-1"));
    }

    #[test]
    fn base_url_prefers_env_override() {
        let key = BASE_URL_ENV;
        let previous = env::var(key).ok();
        env::set_var(key, "https://api.cloud.eu.llamaindex.ai/api/v2/parse/");
        assert_eq!(
            base_url(),
            "https://api.cloud.eu.llamaindex.ai/api/v2/parse"
        );
        match previous {
            Some(value) => env::set_var(key, value),
            None => env::remove_var(key),
        }
    }
}
