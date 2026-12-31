# Changelog

## Unreleased

- The command line can select `--provider llamaparse` to convert PDFs with LlamaCloud Parsing v2 using `LLAMA_CLOUD_API_KEY`; jobs are deleted afterwards, deletion failures are retried, page ranges and embedded images are supported, and Mistral-only metadata enrichment is skipped so the LlamaParse key is never sent to Mistral.
- PDF comic mode converts scanned PDFs with one full-page JPEG or Flate RGB/gray image per page locally without uploading or needing an API key; other comic PDFs use OCR comic mode, keeping text pages and choosing each page's largest image.
- OCR normalization joins running text and continued tables across page boundaries, keeps verse/address lines apart, turns three-star scene breaks into thematic breaks, adds figure/table captions and caption-based image alt text, adds linked EPUB footnotes, renders scripts and MathML formulas, and emits page-break markers with a page list and accessibility metadata.
- EPUB packaging splits subtitles, creators with sort names, publication dates and ISBNs, uses a reader-friendly RTL-aware stylesheet with spreads for dual-page comic images, avoids duplicate cover pages, nests TOC subheadings and comic folders, and sanitizes chapter HTML with an HTML5 parser and XHTML allowlist.
- CBZ conversion supports GIF, WebP and BMP, EXIF rotation, CMYK JPEG, damaged/unsupported page warnings with RAR/7z guidance, richer ComicInfo metadata, spread detection and disk spooling for large archives.
- OCR uploads request owner-only visibility and expiry, report and retry deletion failures, and cache entries are private, atomic, bounded optionally via `BAEGUN_CACHE_MAX_BYTES` and manageable with `baegun cache stats|list|clear`.
- CLI adds `--pages`/`--preview`, `--estimate`, batch `--recursive`, `--skip-existing`, `--dry-run`, `--jobs`, `--json`, `--quiet`/`--verbose`, long-name shortening, destination preflight and bounded epubcheck timeouts.
- Desktop settings save on request, keep the API key in a private app-config file, disable OCR caching, support book language selection, convert CBZ-only queues without a key, list dropped folders, default output next to each source, show job details with retry/open actions, stop conversions cooperatively, keep notices in flow, edit metadata from cached OCR, and ship third-party licence notices.
- The Debian and RPM packages describe Baegun properly, carry its licence and
  appear under Utilities in application menus.
- The window of the packaged app can no longer connect to addresses other than
  its own.
- The window's look for a newer version gives up after fifteen seconds when
  GitHub does not answer, and recognises a release that follows a pre-release.
- The packages carry the copyright notices and licence texts of the work of
  other people that Baegun is made of, in two files next to the program.

## 1.5.0 - 2026-12-28

- CBZ comics become fixed-layout EPUB files on your computer, without an API
  key.
- A failed or cancelled conversion leaves an existing EPUB unchanged.
- Batch summaries count only the current run.
- Update links open only Baegun's own release pages.
- Releases add a Flatpak to the Linux `.deb`, `.rpm` and AppImage.
- The AppImage starts on distributions with a recent Mesa, such as Fedora 45. An
  old Wayland library inside it left the window empty there.

Earlier history lives in the commit log and any GitHub releases.
