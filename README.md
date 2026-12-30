# Baegun

> [!IMPORTANT]
> LLM disclosure: This codebase was written with substantial help from large language models: AI coding agents working from the [`AGENTS.md`](AGENTS.md) brief in this repo.

Baegun is a Rust PDF/CBZ to EPUB converter with two frontends that share the same core conversion engine:

- `baegun` CLI (Rust binary)
- `Baegun` desktop app (Tauri)

**Latest release:** v<!-- version -->1.5.0<!-- /version --> · [Download](https://github.com/L-K-M/Baegun/releases/latest)

PDF conversion uses Mistral OCR to extract structured markdown, images, and tables, then builds chapterized EPUB3 output. The first extracted image from the first PDF page is marked as the EPUB cover image. PDF EPUB metadata is populated from explicit settings, cover/title-page OCR text, PDF metadata, and best-effort Mistral LLM generation from OCR content when needed.

CBZ conversion is fully local and does not require a Mistral API key. JPEG and PNG pages are byte-sniffed, fully decoded under pixel/allocation limits, naturally sorted (including nested paths and numeric names), and packaged as a fixed-layout EPUB with one viewport-sized XHTML spine item per image. `ComicInfo.xml` supplies title, writer, publisher, summary, language, deleted-page filtering, right-to-left reading direction, and front-cover selection when present; explicit metadata options take precedence. Only `Manga=YesAndRightToLeft` enables RTL. Source archive paths never become EPUB paths, and the EPUB identifier hashes the complete source archive.

OCR image payloads are accepted as either raw base64 strings or `data:*;base64,...` data URIs.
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
| Reading a PDF | The whole PDF is uploaded to Mistral's OCR service and deleted there afterwards, unless `--keep-remote-file` is set. A failed deletion is not reported. | Nothing. | None, apart from not converting the PDF. |
| The OCR answer | Nothing more. | Every page's text and pictures, in the OCR cache: `.baegun-cache` in the folder you start the command line program from, and the app cache folder of the operating system for the window (`~/Library/Caches/ch.lkmc.baegun` on macOS, `~/.cache/ch.lkmc.baegun` on Linux). It stays until you delete that folder. | `--no-cache` |
| Title, author, description and subjects, when the PDF's own metadata and its title page do not give all of them | The text of the first pages goes to a Mistral chat model. That happens for most PDFs; there is no switch for it. | The result, as `<key>.metadata.json` in the OCR cache, so it is asked once per book as long as the cache lasts. | |
| The EPUB | Nothing. | The output file. An existing file of that name is replaced only by a finished book. | |
| Looking for a newer version, in the window only | A request to GitHub with Baegun's name and version, at most once a day. | The day of the last check and a version you chose to skip. | |

The source file is never changed (`--delete-source` removes it only after a successful conversion). The window keeps the Mistral key, the output folder and the toggles in its own storage on this computer, unencrypted.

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
| `--api-key TEXT` | Mistral API key for PDF OCR. Falls back to `MISTRAL_API_KEY`; not needed for CBZ. |
| `--title TEXT`, `--author TEXT`, `--publisher TEXT` | Book metadata for the EPUB. Takes precedence over what the PDF and its title page say. |
| `--language TEXT` | Language of the book as a BCP 47 tag. Default: `en`, which lets a PDF's own language win. |
| `--model TEXT` | PDF-only Mistral OCR model name. Default: `mistral-ocr-latest`. |
| `--table-format html\|markdown` | PDF-only extracted table format. Default: `html`. |
| `--extract-header true\|false` | PDF-only OCR header extraction. Default: `true`. |
| `--extract-footer true\|false` | PDF-only OCR footer extraction. Default: `true`. |
| `--include-images true\|false` | Embed PDF OCR images. CBZ pages are always embedded. Default: `true`. |
| `--comic` | PDF-only comic mode. CBZ is already fixed-layout and rejects this option. |
| `--cache-dir PATH` | Directory for caching PDF OCR payloads. Default: `.baegun-cache`. |
| `--no-cache` | Skip the PDF OCR cache; always call the Mistral API for PDFs. |
| `--validate` | Run `epubcheck` on the temporary EPUB after packaging and before atomic publication. |
| `--epubcheck-bin TEXT` | Path or command name for the epubcheck executable. Default: `epubcheck`. |
| `--debug-dir PATH` | Write intermediate PDF pipeline artifacts (OCR JSON and markdown) to this directory. |
| `--keep-remote-file` | PDF-only: do not delete the uploaded file from the Mistral files API after OCR. |
| `--delete-source` | Delete the source book after a successful conversion. Skipped for files that fail. |
| `--fail-on-warn` | Treat epubcheck warnings as errors (exit code 6). |
| `--quiet` | Suppress all non-error output. |
| `--verbose` | Accepted, but prints nothing extra today. |

Input type is selected from a case-insensitive `.pdf` or `.cbz` extension and validated against the file signature. `convert-batch` discovers both formats, preserves relative folder structure for recursive runs (for example `input/nested/a.cbz` -> `output/nested/a.epub`), and suffixes case-insensitive output-name collisions. A PDF only needs an API key on an OCR cache miss; CBZ never uses OCR or the cache.

CBZ archives are read in place without extraction. Baegun rejects encrypted entries, symlinks and other non-regular entries, unsafe paths, duplicate root `ComicInfo.xml`, malformed supported images, excessive entry/page counts, entries over 100 MiB actually expanded, archives over 2 GiB actually expanded, and observed expansion ratios over 1000:1. Reads are bounded independently of declared expanded sizes and accepted entries are consumed through EOF so ZIP CRC checks run. Images are capped at 100,000 pixels per axis, 100 million total pixels, and 512 MiB decoded output. Directories, `__MACOSX`, `.DS_Store`, `Thumbs.db`, and Apple resource forks are ignored.

## Desktop App Notes

- Use **Add Books** or drag and drop to queue PDF and CBZ files.
- Open `Settings...` to set your Mistral API key and conversion toggles (`Include images`, `PDF comic mode`, `Run epubcheck`). The API key is required only while pending PDFs exist.
- Desktop PDF conversions store OCR cache files in the operating system's app cache directory. CBZ conversion is local and emits no OCR/cache progress stage.
- When `Run epubcheck` is enabled, the desktop app looks for `epubcheck` at `EPUBCHECK_BIN`, on `PATH`, in the app's resource folder (no package ships one) and in the common Homebrew and MacPorts folders.
- At start the window asks GitHub whether a newer release exists, at most once a day (see *Where your documents go*). It shows a notice and installs nothing.
- `PDF comic mode` emits one image-first EPUB chapter per PDF page using OCR image payloads. CBZ always emits fixed-layout image pages.
- The queue supports per-file removal, and the conversion progress modal supports canceling the remaining queue after the current file finishes.
- Desktop completion and cancellation summaries count only files included in the current run, not results retained from earlier runs.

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
