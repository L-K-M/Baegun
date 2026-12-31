//! OCR provider abstraction.
//!
//! Each backend turns PDF bytes into the canonical OCR payload
//! ([`MistralOcrResponse`]) and reports how its uploaded document was cleaned
//! up. The rest of the pipeline does not branch on the selected provider.

use crate::cancel::CancelToken;
use crate::errors::Result;
use crate::models::{ConvertConfig, MistralOcrResponse, OcrBackend, RemoteCleanup};

pub(crate) struct OcrOutcome {
    pub payload: MistralOcrResponse,
    pub cleanup: RemoteCleanup,
    pub warnings: Vec<String>,
}

pub(crate) trait OcrProvider {
    fn run(
        &self,
        cfg: &ConvertConfig,
        pdf_bytes: &[u8],
        source_filename: &str,
        cancel: &CancelToken,
    ) -> Result<OcrOutcome>;
}

pub(crate) fn provider_for(backend: OcrBackend) -> &'static dyn OcrProvider {
    match backend {
        OcrBackend::Mistral => &crate::mistral::MistralProvider,
        OcrBackend::LlamaParse => &crate::llamaparse::LlamaParseProvider,
    }
}
