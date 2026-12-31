# Baegun

> [!IMPORTANT]
> LLM disclosure: This codebase was written with substantial help from large language models: AI coding agents working from the [`AGENTS.md`](AGENTS.md) brief in this repo.

Baegun is a Rust PDF/CBZ to EPUB converter with two frontends that share the same core conversion engine:

- `baegun` CLI (Rust binary)
- `Baegun` desktop app (Tauri)

**Latest release:** v<!-- version -->1.5.0<!-- /version --> · [Download](https://github.com/L-K-M/Baegun/releases/latest)

PDF conversion uses Mistral OCR by default (a LlamaParse provider is also available on the command line) to extract structured markdown, images, and tables, then builds chapterized EPUB3 output. OCR and table markup is parsed with an HTML5 parser and rendered through an explicit XHTML allowlist, so scripts, forms, remote images, unsafe links, and XML-invalid characters do not enter the book. Supported inline MathML stays readable as a formula. At the nesting limit, list items retain their text and item boundaries. A table that is the last content on a page and continues as the first table on the next page is joined into one table. Repeated leading `<th>` header rows are left out of the continuation, and all data rows are kept even when equal. The table of contents nests subheadings under chapters, original PDF pages become a page list with page-break markers (`epub:type="pagebreak" role="doc-pagebreak"` and an `aria-label`) and printed page labels where available, and package metadata declares truthful accessibility modes, features (including `pageBreakMarkers`) and hazards plus `pageBreakSource` naming the source PDF by title and publisher. The stylesheet uses relative sizes, no forced font family or colors so reader font, size and dark mode preferences apply, hyphenates by language, wraps table cells, and uses smaller table text on narrow pages. Right-to-left languages get an RTL spine and content direction, and XHTML documents carry both `xml:lang` and `lang`. In PDF comic mode, a scanned PDF whose pages are each one full-page embedded JPEG or Flate RGB/gray image is converted locally without uploading it or requiring an API key; other comic PDFs use OCR. Normalization conservatively rejoins sentences and hyphenated words split at PDF page boundaries while preserving headings, lists, tables, images, verse-like lines, complete sentences, and CJK text spacing. A scene break written as three star-only lines becomes a thematic break instead of empty list bullets. Image captions labelled Figure, Fig., Plate, Illustration, Diagram, Chart, Map, Photo and their German/Dutch/French/Italian equivalents become figure/table captions and conservative image alt text. The first extracted image from the first PDF page is marked as the EPUB cover image; a separate cover page is added only when that image is not already shown in a chapter. PDF EPUB metadata is populated from explicit settings, PDF metadata (rejecting office or placeholder junk), imprint ISBN/year lines, best-effort Mistral LLM generation from OCR content, and conservative cover/title-page OCR inference as a fallback. OPF output splits main titles and subtitles, emits multiple authors with `file-as` sort names, adds a publication year, and keeps a separate ISBN identifier when one is found. PDF Info strings are decoded from raw bytes as UTF-16 (big or little endian), UTF-8 with or without a byte-order mark, or PDFDocEncoding; balanced parentheses and octal escapes are handled, and characters XML does not allow are removed before packaging.

CBZ conversion is fully local and does not require a Mistral API key. Fixed-layout EPUBs use `rendition:spread=auto`, alternate `page-spread-left`/`page-spread-right` spine properties (starting right for LTR and left for RTL), and mark wide double-page images with `rendition:page-spread-center` so readers do not squeeze them into one page; a new pair starts on the left for LTR and on the right for RTL after a centered spread.  JPEG, PNG, GIF, WebP, and BMP pages are byte-sniffed, fully decoded under pixel/allocation limits, naturally sorted (including nested paths and numeric names), and packaged as a fixed-layout EPUB with one viewport-sized XHTML spine item per image. WebP, GIF, and BMP pages are converted to PNG or JPEG (transparent pages stay PNG, and pages whose PNG would be clearly larger become JPEG at quality 90); JPEG EXIF orientation is applied with RGB ICC profiles kept; CMYK JPEGs are converted to RGB without the CMYK profile; and converted pages are summarized by kind while rotated or skipped pages are named (up to five, then a count). `ComicInfo.xml` supplies title, writer, publisher/imprint, summary, language, series/number, volume, date, genres/tags, credits (penciller, inker, colorist, letterer, cover artist, editor, translator), GTIN/ISBN, web source, deleted-page filtering, right-to-left reading direction, and front-cover selection when present; explicit metadata options take precedence. Folder paths become nested table-of-contents groups while the page-list stays flat. Only `Manga=YesAndRightToLeft` enables RTL. Source archive paths never become EPUB paths, and the EPUB identifier hashes the complete source archive.

OCR image payloads are accepted as either raw base64 strings or `data:*;base64,...` data URIs. PDF uploads request owner-only visibility and, when deletion is expected, a one-hour expiry. A failed remote deletion is reported and stored for retry on the next online conversion; `--keep-remote-file` skips deletion, omits the expiry and does not store a pending cleanup.
Metadata generation uses the configured Mistral API key and is skipped when enough metadata is already present or no API key is available.

Before cache or Mistral work begins, Baegun rejects an output path that identifies the input file, including noncanonical paths, symlinks, and hard links where the platform supports them. The identity check is repeated before temporary-file creation and immediately before publication. EPUBs are packaged into a securely created temporary file in the destination directory, optional `epubcheck` validation runs against that temporary EPUB, and successful conversion atomically replaces the destination on supported Unix and Windows platforms. Packaging, validation, or publication errors leave an existing destination unchanged and clean up the temporary file.

## Install on macOS

- Open the `.dmg` from the [latest release](https://github.com/L-K-M/Baegun/releases/latest) and drag **Baegun** into Applications.
- Baegun is not signed with an Apple developer certificate, so macOS refuses to open it at first and says that it cannot verify the app or that the app is damaged. Choose **Done**, then **Open Anyway** under **System Settings > Privacy & Security**. On macOS 14 or earlier, right-click Baegun and choose **Open** instead. If neither is offered, take the mark off that the browser put on the download: `xattr -d com.apple.quarantine /Applications/Baegun.app`.

## Install on Windows

- Run `Baegun_<version>_x64-setup.exe` from the [latest release](https://github.com/L-K-M/Baegun/releases/latest).
- Windows SmartScreen warns because the program is not signed. Choose **More info**, then **Run anyway**.
- When the computer has no Microsoft Edge WebView2 yet, the installer downloads it, so it needs a connection to the internet.

## Install on Linux

The [latest release](https://github.com/L-K-M/Baegun/releases/latest) has x86_64 packages:

- Debian, Ubuntu: `sudo apt install ./Baegun_<version>_amd64.deb`
- Fedora: `sudo dnf install ./Baegun-<version>-1.x86_64.rpm`
- openSUSE: `sudo zypper install --allow-unsigned-rpm ./Baegun-<version>-1.x86_64.rpm`
- Flatpak: `flatpak install ./Baegun-<version>-linux.flatpak`. It uses the GNOME runtime from [Flathub](https://flathub.org/setup) and can read and write your home folder. It has no `epubcheck`.
- AppImage: make the file executable and run it.

## Where your documents go

A comic (`CBZ`) never leaves your computer. A `PDF` does:

| Step | What leaves this computer | What stays on this computer | To avoid it |
|---|---|---|---|
| Reading a PDF | The whole PDF is uploaded to Mistral's OCR service with owner-only visibility and a one-hour expiry. After OCR it is deleted unless `--keep-remote-file` is set; a failed deletion is reported as a warning and retried on a later online conversion. | Nothing. | None, apart from not converting the PDF. |
| The OCR answer | Nothing more. | Every page's text and pictures, in the OCR cache: `.baegun-cache` in the folder you start the command line program from, and the app cache folder of the operating system for the window (`~/Library/Caches/ch.lkmc.baegun` on macOS, `~/.cache/ch.lkmc.baegun` on Linux). Entries are written atomically with owner-only permissions where supported and have no default size limit; set `BAEGUN_CACHE_MAX_BYTES` to cap the cache, or use `baegun cache stats|list|clear`. It stays until you clear or delete that folder. | `--no-cache` |
| Title, author, description and subjects, when the PDF's own metadata and its title page do not give all of them | The text of the first pages goes to a Mistral chat model. That happens for most PDFs; there is no separate switch for it. | The result, as `<key>.metadata.json` in the OCR cache, so it is asked once per book as long as the cache lasts. | |
| The EPUB | Nothing. | The output file. An existing file of that name is replaced only by a finished book. | |
| Looking for a newer version, in the window only | A request to GitHub with Baegun's name and version, at most once a day. | The day of the last check and a version you chose to skip. | |

The source file is never changed (`--delete-source` removes it only after a successful conversion). The window keeps the Mistral key in a private app-config file (owner-only permissions where supported, never in WebView storage; legacy `localStorage` keys are migrated once), and keeps the output folder and conversion toggles in local storage on this computer, unencrypted. `MISTRAL_API_KEY` is a fallback when no key is saved.

## Prerequisites

- Rust toolchain (`cargo`, `rustc`)
- Node 22.17+
- npm 10+
- Optional: `epubcheck` if you want `--validate`

## Build and Run

Build GUI program:

```bash
npm install
npm run tauri build
```

Build CLI binary:

```bash
npm install
cargo build -p baegun-cli --release
cargo install --path crates/baegun-cli --force --bin baegun
```

This installs to `~/.cargo/bin/baegun` by default.

Alternatively, you can build and copy the binary manually:

```bash
cargo build -p baegun-cli --release
sudo install -m 755 target/release/baegun /usr/local/bin/baegun
```

## CLI Usage

```bash
baegun convert INPUT [OPTIONS]
```

Batch folder conversion:

```bash
baegun convert-batch INPUT_DIR [OPTIONS]
```

Common options:

| Option | Description |
|---|---|
| `-o, --output PATH` | Output EPUB path (single-file `convert`). Defaults to the input path with an `.epub` extension. |
| `-o, --output-dir PATH` | Output directory (`convert-batch`). Defaults to `INPUT_DIR`. |
| `--recursive` | Scan nested folders (`convert-batch` only). |
| `--api-key TEXT` | API key for the selected OCR provider. Falls back to `MISTRAL_API_KEY` or `LLAMA_CLOUD_API_KEY`; not needed for CBZ. |
| `--provider TEXT` | PDF OCR backend: `mistral` or `llamaparse`. Default: `mistral`. |
| `--model TEXT` | Mistral OCR model name (Mistral only). Default: `mistral-ocr-latest`. |
| `--language LANG` | Book language as a BCP-47 tag such as `en`, `de-1901` or `zh-Hant`. Incomplete tags such as `en-x` stop conversion. Omit the option to detect the language from the book, with `en` as the fallback. |
| `--title TEXT` | Explicit book title, overriding detected metadata. |
| `--author TEXT` | Explicit author, overriding detected metadata. |
| `--publisher TEXT` | Explicit publisher, overriding detected metadata. |
| `--pages RANGE` | PDF-only 1-based page selection, for example `1-10` or `1,3,5-7`. The selection is included in the OCR cache key. |
| `--preview` | PDF-only shortcut for `--pages 1-10`, useful for trying the first ten pages before paying for the whole book. |
| `--estimate` | Print the estimated PDF page count and approximate OCR cost without converting or calling the service. Also works with `convert-batch`. |
| `--table-format html\|markdown` | PDF-only extracted table format. Default: `html`. |
| `--extract-header true\|false` | PDF-only OCR header extraction. Default: `true`. |
| `--extract-footer true\|false` | PDF-only OCR footer extraction. Default: `true`. |
| `--include-images true\|false` | Embed PDF OCR images. CBZ pages are always embedded. Default: `true`. |
| `--comic` | PDF-only comic mode. CBZ is already fixed-layout and rejects this option. |
| `--cache-dir PATH` | Directory for caching PDF OCR payloads. Default: `.baegun-cache`. |
| `--no-cache` | Skip the PDF OCR cache; always call the Mistral API for PDFs. |
| `--validate` | Run `epubcheck` on the temporary EPUB after packaging and before atomic publication. |
| `--epubcheck-bin TEXT` | Path or command name for the epubcheck executable. Default: `epubcheck`. |
| `--epubcheck-timeout SECONDS` | Stop epubcheck and fail validation if it runs longer than this. Default: 120. |
| `--debug-dir PATH` | Write intermediate PDF pipeline artifacts (OCR JSON and markdown) to this directory. |
| `--keep-remote-file` | PDF-only: do not delete the uploaded PDF or parse job from the OCR provider's service; also omits the Mistral expiry and does not store a pending cleanup. |
| `--delete-source` | Delete the source book after a successful conversion. Skipped for files that fail and for skipped books. A deletion failure is an error (nonzero exit). |
| `--fail-on-warn` | Treat epubcheck warnings as errors (exit code 6). |
| `--skip-existing` | Batch only: skip books whose target EPUB already exists. Useful for resuming an interrupted shelf. |
| `--dry-run` | Print a plan (each book, output path, local/cached OCR page count, estimated paid OCR pages) without uploading or writing anything. |
| `--jobs N` | Batch only: convert up to N books at once (1-8, default 1). |
| `--json` | Print JSON Lines: one object per book, plus one summary object for a batch. Human diagnostics stay on stderr. |
| `--quiet` | Suppress all non-error output. Cannot be combined with `--verbose`. |
| `--verbose` | Print resolved settings, per-stage progress, timings and validation/scan diagnostics on stderr. |

Cache management:

```bash
baegun cache stats [--cache-dir PATH]
baegun cache list [--cache-dir PATH]
baegun cache clear [--cache-dir PATH]
```

OCR cache files are written atomically with owner-only permissions where supported. There is no cache size limit by default because every entry was paid for; set `BAEGUN_CACHE_MAX_BYTES` to cap it, in which case the oldest generated entries are removed first and the removed entries are reported in the conversion warnings. A corrupt entry is left in place and treated as a cache miss, and a failed cache write is reported as a warning without discarding the converted book. `--no-cache` skips reading and writing the cache for sensitive documents; it overrides the size cap.

Preflight example:

```bash
baegun convert --estimate book.pdf
baegun convert --preview book.pdf -o preview.epub
baegun convert book.pdf --pages 1-10,20 -o selected.epub
```

The estimate uses local page objects, including Flate-compressed `/ObjStm` object streams (or the largest page-tree `/Count`), and the December 2026 OCR price of $4 per 1,000 pages shown at https://docs.mistral.ai/models/ocr-4-1; it never contacts the service. In the desktop window, the line under the queue shows the pending PDFs, approximate pages and approximate cost. Page selections are 1-based and converted to the service's 0-based `pages` ranges. Selecting pages on a CBZ file is rejected because CBZ conversion is local and already free.

Input type is selected from a case-insensitive `.pdf` or `.cbz` extension and validated against the file signature. `convert-batch` discovers both formats, preserves relative folder structure for recursive runs (for example `input/nested/a.cbz` -> `output/nested/a.epub`), and suffixes case-insensitive output-name collisions. Derived output names that would exceed the filesystem's 255-unit filename limit are shortened before `.epub` (and any `-N` collision suffix), so very long input names still convert; explicit `-o` paths are used as given. A PDF only needs an API key on an OCR cache miss; CBZ never uses OCR or the cache. Recursive scans do not follow symbolic links (directory links, linked book files and link cycles are skipped with a warning on stderr); unreadable subfolders are skipped with a warning instead of aborting the whole shelf, and `--delete-source` only removes regular files inside the input tree. PDF destinations are checked for writability, directory collisions and source identity before any cache or network work. Batch exits nonzero when any conversion or source deletion fails; the exit code is the kind of the first failure in input order.

A dry run (`--dry-run`) reads local files and the OCR cache only. It reports each book's planned action, whether its OCR payload is cached, the estimated number of OCR pages to upload (from the cached payload or a local page-count scan) and whether an API key is needed. `--jobs` reports progress as books finish; the final summary stays deterministic. `--skip-existing` treats an existing regular file at the target path as done and leaves it untouched, even when it is invalid. `--json` emits one JSON object per book and one summary object for a batch; human diagnostics stay on stderr.

CBZ archives are read in place without extraction. When a CBZ archive's declared page data exceeds 32 MiB, validated page bytes are spooled to a temporary file and streamed into the EPUB instead of all being held in memory; small archives stay in memory. Baegun rejects encrypted entries, symlinks and other non-regular entries, unsafe paths, duplicate root `ComicInfo.xml`, excessive entry/page counts, entries over 100 MiB actually expanded, archives over 2 GiB actually expanded, and observed expansion ratios over 1000:1. Unreadable, CRC-damaged, compressed-data-damaged or unsupported image pages are skipped with warnings (and the conversion fails if no readable pages remain); RAR, 7z and other non-ZIP comic archives get an actionable message explaining that a ZIP-based `.cbz` is required. Archive structure and size/count limits remain fatal errors. Reads are bounded independently of declared expanded sizes and accepted entries are consumed through EOF so ZIP CRC checks run. Images of JPEG, PNG, GIF, WebP, and BMP pages are capped at 100,000 pixels per axis, 100 million total pixels, and 512 MiB decoded output. Directories, `__MACOSX`, `.DS_Store`, `Thumbs.db`, and Apple resource forks are ignored. CBZ metadata, page conversion, and naming are described above.

Validation runs `epubcheck` with a timeout (default 120 seconds, `--epubcheck-timeout` to change it). On timeout the validator process tree is stopped and validation fails with exit code 6, leaving any existing EPUB untouched. Output from the validator is captured up to a bounded size, keeping the beginning and the last few KiB (where epubcheck prints its summary); warning/error counts come from epubcheck's summary line (`Messages: N fatals / N errors / N warnings / N infos`, counting fatals as errors) or from diagnostic lines, not from matching words inside messages or file names.

## OCR providers

The CLI selects a PDF OCR backend with `--provider`:

- `mistral` (default) uses Mistral OCR, reads `MISTRAL_API_KEY`, requests owner-only upload visibility with a one-hour expiry, and deletes the uploaded file after OCR unless `--keep-remote-file` is set.
- `llamaparse` uses the LlamaCloud Parsing v2 API (`POST /api/v2/parse/upload`), reads `LLAMA_CLOUD_API_KEY`, and uses the `cost_effective` tier with `version: "latest"`. Set `LLAMA_CLOUD_BASE_URL` to target the EU region (for example `https://api.cloud.eu.llamaindex.ai/api/v2/parse`). The parse job is deleted after the result is downloaded unless `--keep-remote-file` is set; deletion failures are reported as warnings and retried on a later online conversion. `--pages`/`--preview` map to `page_ranges.target_pages`, `--table-format` maps to markdown or HTML tables, and embedded images are downloaded where LlamaParse returns them. LLM metadata enrichment is Mistral-only, so LlamaParse conversions use explicit, PDF-embedded, and cover/title-page metadata instead; `--model` applies only to Mistral, and `--estimate` shows page counts without a LlamaParse cost estimate.

The desktop window currently uses Mistral OCR only; there is no provider control in Settings.

The OCR cache key includes the provider, so a Mistral result is never reused for a LlamaParse conversion.

## Desktop App Notes

- Use **Add Books** or drag and drop to queue PDF and CBZ files. Dropping a folder adds the PDF and CBZ books inside it recursively (bounded, symlinks and hidden entries skipped); dropping a folder on the Output directory field sets the output folder. An empty Output directory means **Next to each book**: each result is written beside its source file (like the CLI), and Convert All works without choosing a folder. Only a folder you choose, type or drop there is saved. If Convert All is disabled, the footer says why. **Open Target Folder** opens the chosen folder, or the folder of the last finished book when the field is empty.
- Open `Settings...` to set your Mistral API key, `Book language` (`Auto-detect` or a specific language), and conversion toggles (`Include images`, `PDF comic mode`, `Run epubcheck`, `Cache OCR results on this computer`). The API key is required to convert pending PDFs; without a key, the button becomes **Convert CBZ Only**, converts pending local CBZ files, and leaves PDFs pending. Changes to conversion settings take effect when you click Save; Cancel, Escape, or clicking outside discards the draft.
- The desktop app stores a saved API key outside WebView storage in a private app-config file (owner-only permissions where supported), never displays it again, and passes it to the backend inside Rust. A key previously saved in `localStorage` by older versions is migrated once and removed from window storage. `MISTRAL_API_KEY` is used as a fallback when no key is saved; CBZ conversion needs no key.
- Turning off `Cache OCR results on this computer` passes `no_cache` so PDF pages are not stored in the app cache. The settings dialog explains that PDFs are uploaded to Mistral and deleted afterwards while CBZ stays local. Desktop PDF conversions store OCR cache files in the operating system's app cache directory; CBZ conversion is local and emits no OCR/cache progress stage. Cache write failures are reported as warnings while the converted book is kept.
- When `Run epubcheck` is enabled, the desktop app resolves `epubcheck` from `PATH`, bundled resources, common Homebrew/MacPorts locations, or `EPUBCHECK_BIN`. The request cannot name an arbitrary validator program.
- Desktop requests accept an existing PDF/CBZ source and an `.epub` target named after the source (with an optional numeric collision suffix) directly inside an existing directory. Cache files always stay in the app cache directory (a request may set `no_cache: true` to read and write nothing there), no debug directory is written, and uploaded PDFs are always deleted after OCR: deletion failures are reported and retried on a later online conversion. The request cannot choose cache/debug directories or retention settings.
- At start the window asks GitHub whether a newer release exists, at most once a day, and shows a notice when it is newer. It installs nothing. (See *Where your documents go*.)
- `PDF comic mode` first checks the PDF locally: when every page is one upright full-page embedded JPEG (`DCTDecode`) or 8-bit RGB/gray `FlateDecode` image and nothing else visible is painted on it, it builds a fixed-layout EPUB with no upload, OCR cache or API key. Anything painted after the picture (visible text, path fills/strokes, shading, inline images, another image or a form XObject), non-white painting before it that the picture does not cover, page rotation, inverted or non-identity `Decode` arrays, masks, visible annotation appearances, legacy/unsupported filters or partial-page images send the whole document to the OCR comic mode, which uses one image-first chapter per OCR page, keeps every OCR page, and picks the largest image supplied for that page. If OCR supplies only text or a link to a missing picture, the page keeps its text; empty pages stay blank. White backgrounds and invisible text (`Tr` 3 or 7) are ignored. CBZ always emits fixed-layout image pages.
- The queue supports per-file removal, per-row details, a per-book details dialog with Retry, **Open Book**, **Show in Folder** and Retry Failed, and a conversion progress modal whose cancel button stops the running conversion cooperatively (retry sleeps, network cleanup, stage boundaries) as well as the remaining queue. OCR requests already in flight finish or time out, their uploaded file is still deleted, and a paid OCR answer received before cancellation is cached.
- Finished rows show the resolved title and author and offer an edit action that rebuilds the EPUB from cached OCR text with explicit title, author, and publisher overrides, without making another OCR request. If the OCR cache is no longer available, the rebuild asks for a normal conversion with an API key.
- Desktop completion and cancellation summaries count only files included in the current run, not results retained from earlier runs.

## Licence

Baegun's own code is in the public domain (the Unlicense; see [LICENSE](LICENSE)). The packages contain the work of other people under their own licences: Rust crates, the Rust standard library, the parts of the window, and the two fonts of its look. Their copyright notices and licence texts travel with every package as `THIRD-PARTY-NOTICES.txt` and `RUST-STANDARD-LIBRARY-COPYRIGHT.html` in the program folder. [`scripts/third-party-notices.mjs`](scripts/third-party-notices.mjs) writes them; [`src-tauri/licenses/README.md`](src-tauri/licenses/README.md) says where each text comes from.

# Development

Run Tauri desktop app in dev mode:

```bash
npm run tauri dev
```
CLI:

```bash
cargo run -p baegun-cli -- convert ./input.pdf -o ./output.epub --api-key "$MISTRAL_API_KEY"
cargo run -p baegun-cli -- convert ./comic.cbz -o ./comic.epub
```

See [AGENTS.md](AGENTS.md) for more details.
