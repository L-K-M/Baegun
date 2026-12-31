# Engineering Analysis and Roadmap

[December 2026 review](#december-2026-review) covers the 53 open drafts, the earlier fixes to keep, and the remaining work. The original roadmap below dates from July 2026.

This is the maintained forward-looking roadmap for Baegun. It folds in the full
project review originally captured in `sol.md` (PR #9, closed as superseded by
this document) while removing completed work from the active backlog. Keep this
document aligned with behavior and delete items when they are implemented and
verified; do not leave completed tasks mixed into future work.

## Recently Merged

These changes have landed on `main` and are intentionally not duplicated in the
active backlog. If any is later reverted without replacement, restore its
relevant items below.

- PR #10: local CBZ-to-EPUB conversion, guarded ZIP reads, natural page ordering,
  JPEG/PNG decoder validation, bounded `ComicInfo.xml`, deleted-page filtering,
  cover/RTL handling, fixed-layout EPUB, CLI/desktop support, and local-only CBZ UX.
- PR #11: strict release tag/version gate across Cargo, npm, and Tauri versions.
- PR #12: updater browser links restricted to the project's exact HTTPS GitHub
  release path.
- PR #13: desktop completion/cancellation summaries scoped to the current run.
- PR #15: repository-wide Rust formatting and current-stable Clippy baseline restored.
- PR #16: source/output filesystem identity protection and staged, validated, atomic
  EPUB publication with failure preservation.
- PR #8: design doc for pluggable OCR providers (`docs/ocr-providers.md`).

Known limitations of the first CBZ slice remain active below: memory streaming,
additional image compatibility profiles, richer ComicInfo metadata, user controls,
inspection/contact sheets, cancellation, and reader/epubcheck smoke
coverage.

## Recommended Sequence

### P0: Data Safety and Trust Boundaries

1. Sanitize OCR-derived content into valid, inert XHTML.
2. Move the Mistral API key out of WebView storage and narrow Tauri IPC authority.
3. Surface and retry remote upload cleanup failures.
4. Make cache/debug storage private, atomic, bounded, and manageable.

### P1: Correctness and Responsiveness

1. Make image references page-scoped and validate all OCR image assets.
2. Replace misleading PDF comic mode with real page rasterization and fixed layout.
3. Add active-job cancellation and bounded validation subprocesses.
4. Stream large PDF/CBZ inputs and EPUB assets instead of retaining every byte.
5. Preflight destination validity/conflicts before paid OCR.
6. Return stable structured errors and partial-success results through Tauri.

### P2: Product and Quality

1. Add CBZ inspection, metadata/cover/direction controls, and compatibility profiles.
2. Improve metadata/chapter inference and validation visibility.
3. Complete keyboard, accessibility, responsive layout, and error UX work.
4. Strengthen release distribution, CI coverage, and supply-chain artifacts.
5. Add cache tools, reader actions, privacy receipts, and test/benchmark coverage.

## Core Conversion Safety

### EPUB XHTML Parsing and Sanitization

Severity: High

References: `crates/baegun-core/src/normalize.rs:642-795`,
`crates/baegun-core/src/epub.rs`

Raw OCR/table HTML passes through Markdown rendering. Regex repair does not guarantee
well-formed XML and does not remove scripts, forms, event handlers, unsafe URLs,
remote tracking resources, or unsafe SVG. HTML named entities such as `&nbsp;` are
not automatically valid XML entities. OPF properties for scripted, SVG, MathML, and
remote content are not derived.

Required behavior:

- Parse rendered content with an HTML5 parser.
- Apply an explicit EPUB-safe element/attribute/URL allowlist.
- Strip active and remote content by default.
- Remove XML 1.0-invalid characters from generated XML and metadata.
- Serialize well-formed XHTML rather than repairing markup with regexes.
- Derive required manifest properties from the final DOM.

Tests should include malformed tables, `&nbsp;`, invalid numeric entities, NUL/control
characters, scripts, event attributes, forms, remote images, SVG, and MathML. Parse
every generated XML document and run epubcheck over adversarial fixtures.

### OCR Image Identity and Validation

Severity: High

References: `crates/baegun-core/src/normalize.rs:173-227`,
`crates/baegun-core/src/normalize.rs:387-419`

OCR image IDs are treated as globally unique even though page-local IDs can repeat.
Later assets may be discarded or references may point to an earlier page. Missing
payloads can leave broken references; one invalid base64 image aborts the book; media
type is inferred from the filename rather than bytes; unsupported resources can enter
the package; fallback names can collide.

Required behavior:

- Key references by `(page.index, image.id)` and replace within that page.
- Generate collision-proof internal names independent of OCR IDs.
- Sniff decoded bytes/data URI media type and validate dimensions/content.
- Remove or replace every unresolved placeholder.
- Transcode only under an explicit compatibility policy.
- Return structured warnings for skippable assets and support strict mode.

### PDF Comic Mode

Severity: High

References: `crates/baegun-core/src/normalize.rs:108-151`,
`crates/baegun-core/src/epub.rs`, `README.md`

Mistral image regions are not guaranteed full PDF page renders. Choosing the first
region can select a panel/logo, and pages without a region are silently skipped.
The current claim of one page image per source page is therefore unreliable.

Required behavior:

- Rasterize complete PDF pages locally or use a source guaranteed to return page
  images.
- Require source/output page-count equality and report any missing page.
- Use the fixed-layout publication support introduced for CBZ.
- Avoid a duplicate first-page cover spine item.
- Capture actual viewport dimensions, direction, orientation, and spread policy.

### Input and Configuration Validation

Severity: Medium

Validate before network or destructive work:

- PDF/CBZ extension and signature, source size, regular file, and stable open handle.
- Source/output distinction and destination policy.
- Nonempty OCR model and valid option combinations.
- BCP-47 language tags and XML-safe metadata.
- Mistral size limits before upload.
- Output directory existence/type/writability before OCR.

The generic source detection added by PR #10 covers extension/signature only; the
remaining validation still belongs in a central `ConvertConfig::validate`-style seam.

## Privacy, Cache, and Remote Lifecycle

### Remote File Cleanup

Severity: High

References: `crates/baegun-core/src/mistral.rs:35-56`,
`crates/baegun-core/src/mistral.rs:241-255`

Remote delete failures are discarded even though the product promises default
deletion. The response is not checked for confirmed deletion, and process termination
can strand an upload.

Required behavior:

- Request narrow user visibility and a short expiry where supported.
- Retry cleanup with a bounded, cancellation-independent finalization path.
- Parse deletion confirmation.
- Return cleanup status/warnings in `ConvertSummary` and desktop/CLI output.
- Offer strict privacy mode where unconfirmed cleanup is a failure.
- Securely persist pending remote IDs for cleanup retry after restart.

### Cache and Debug Storage

Severity: High

References: `crates/baegun-core/src/cache.rs`, `crates/baegun-core/src/lib.rs`

OCR text and image payloads use ambient permissions and direct writes. Concurrent or
interrupted writers can corrupt data; symlink handling is unsafe; cache growth is
unbounded; batch debug filenames overwrite one another; a cache write failure can
abort after paid OCR.

Required behavior:

- Private directories/files (`0700`/`0600` where available).
- Temporary writes plus atomic rename and safe symlink policy.
- Per-key locking for concurrent conversions.
- Shared semantic validation for cached and fresh OCR payloads.
- Quarantine invalid entries and treat optional cache writes as warnings.
- Size/age retention, stats, clear, and per-conversion no-cache controls.
- Per-input/hash debug subdirectories with the same privacy policy.

### Cache Key and Moving Models

Severity: Medium

Reference: `crates/baegun-core/src/cache.rs:7-20`

Variable fields are concatenated without tags/lengths, allowing ambiguous boundaries.
Moving aliases such as `mistral-ocr-latest` can keep stale payloads indefinitely.

Hash a versioned canonical structure with explicit field names and lengths. Separate
pipeline schema version from package version. Pin concrete models or apply TTL and
resolved-model revalidation for moving aliases.

### API Key Storage

Severity: High

References: `src/routes/+page.svelte:41-173`, `src-tauri/tauri.conf.json`

The Mistral key is serialized in plaintext WebView `localStorage`, including partial
values while typing. Move it to the OS credential store through a narrow Rust API.
JavaScript should receive only configured/not-configured state, not the saved secret.
Offer an explicit remember-key policy and tighten production CSP WebSocket/connect
allowances separately from development.

## Performance and Cancellation

### Active-Job Cancellation

Severity: High

Desktop cancellation currently stops only before the next queue item. Upload, retry
sleep, OCR, normalization, CBZ decode, packaging, and epubcheck cannot be interrupted.

Add backend job IDs and cancellation tokens. Check cancellation between and within
stages, make retry delays interruptible, use cancellation-aware HTTP, stop child
process trees, remove temporary output, and still attempt remote cleanup.

Tests: cancel during upload, rate-limit delay, normalization, CBZ page reads, packaging,
and validation; assert bounded latency, no partial destination, and cleanup attempt.

### Memory and Streaming

Severity: High for large scanned books

The PDF path holds the full source, multipart clone, OCR base64, cloned pages, decoded
images, Markdown, XHTML, and EPUB assets. The first CBZ implementation enforces limits
and bounded reads but retains accepted page images in memory until packaging.

Future architecture:

- Stream PDF hashing and file-backed multipart upload.
- Avoid cloning OCR pages and release base64 as soon as decoded.
- Spool or stream chapter/assets into the package writer.
- Represent assets as memory/file/archive-entry sources rather than mandatory `Vec<u8>`.
- For CBZ, retain central-directory/page metadata and stream one page into EPUB.
- Bound transcoding workers and decoded pixel memory.
- Measure peak RSS and cancellation latency with large fixtures.

### Retry Policy

Severity: Medium

Only OCR retries; `Retry-After` and jitter are ignored; upload/metadata/delete do not
share policy; a 300-second timeout applies per attempt. Centralize retry classification,
bounded total deadline, jitter, `Retry-After`, and cancellation. Treat ambiguous upload
timeouts carefully because blind retries can create orphan files.

### Packaging CPU and Reproducibility

- PR #10 stores already-compressed JPEG/PNG/GIF/WebP EPUB entries, resolving the
  needless image-deflate issue when merged.
- EPUB output still embeds the current UTC `dcterms:modified`, so identical inputs are
  not byte reproducible. Support an explicit timestamp or `SOURCE_DATE_EPOCH` mode.
- Table placeholder replacement repeatedly compiles regexes/rescans text. Parse once
  or build a page-local replacement map after profiling table-heavy fixtures.

## Metadata and Structure Quality

### Header/Footer Semantics

The options are documented as including headers/footers, but extracted dedicated
values are stripped and never reinserted. Separate API detection from output policy,
for example request detection versus preserve running matter, and document both.

### Metadata Precedence and Provenance

Configured `en` is treated as an unset sentinel and can be overridden. Weak first-line
cover inference outranks PDF metadata. Name heuristics are ASCII-centric. LLM failures,
truncation, provenance, cache failures, and repeated costs are hidden.

Required behavior:

- Represent explicit language as an option and honor it unconditionally.
- Track source/provenance/confidence for each field.
- Prefer resolved PDF Info/XMP over weak cover guesses unless title-page evidence is
  strong.
- Use a maintained PDF parser for active Info/XMP, encoding, object streams, and
  incremental updates under resource limits.
- Return metadata generation warnings and provenance.
- Use schema-constrained output, adequate token limits, and bounded negative caching.
- Improve Unicode/non-Western contributor inference.

### Chapter Splitting

One H1 anywhere suppresses all H2 candidates, so an H1 book title plus H2 chapters can
collapse into one chapter. A final explicit chapter under 400 characters is merged,
which can erase epilogues or acknowledgements.

Score headings by repetition, position, and density. Preserve explicit-heading
boundaries regardless of body length; make heuristic merging configurable and test
mixed H1/H2, decorative headings, short final chapters, Setext, and chapter lines.

### CBZ Metadata and Reader Controls

PR #10 provides title, writer, publisher, summary, language, deleted pages, cover,
legacy XML encodings, and strict RTL handling. Future work:

- Map series, number, volume, date, imprint, GTIN/web, genres/tags, characters/teams/
  locations, and contributor roles.
- Use EPUB collection/group-position and MARC role refinements.
- Add explicit reading direction, spread, cover page, sort mode, and image profile.
- Handle EXIF orientation when deriving viewport dimensions.
- Add conservative/modern profiles for GIF, WebP, BMP/TIFF/AVIF transcoding policy;
  keep unsafe SVG rejected unless sanitized.
- Decide nested/non-root ComicInfo policy and surface metadata warnings.

## Validation and Result Modeling

### epubcheck Process Control

Severity: High

`Command::output` can hang indefinitely and buffer unlimited output. Warning/error
counts are uppercase substring occurrences rather than structured diagnostics.

Use epubcheck machine-readable output where available, enforce timeout/cancellation,
bound retained diagnostics, kill the process tree, and keep a log only when requested.
Prefer a bundled verified validator over mutable `PATH`, or clearly present validation
as an external-tool feature.

### Partial Success and Structured Errors

An EPUB is written before validation. A validation failure is surfaced as total
conversion failure, and the desktop drops the output path. Tauri also discards
`ErrorKind` and returns only message text, preventing global/file-specific handling.

Return versioned structured payloads:

- Stable error code/kind/message and optional details.
- Packaging result/output path independent of validation status.
- `done`, `done_with_warnings`, validation failure, and conversion failure states.
- Validation counts/report, cache state, remote cleanup, metadata provenance, and
  recoverable warnings.

Add an internal structural validator for required ZIP order/mimetype, XML well-formedness,
manifest/spine/nav integrity, unique IDs/paths, media type, viewport, cover, and layout
consistency even when external epubcheck is unavailable.

## CLI and Batch Work

### Recursive Symlink Safety

Severity: High

`path.is_dir()` follows directory symlinks without cycle detection or a canonical root
boundary. Recursive batches can leave the requested tree, loop, upload external files,
and delete them with `--delete-source`.

Use `symlink_metadata`; do not follow directory symlinks by default. If opt-in following
is added, track filesystem identity, enforce root boundaries, and deduplicate file
identity before conversion/deletion.

### Output and Deletion Reporting

- Preflight every batch output and existing file before conversion.
- Use platform/filesystem-aware collision behavior; PR #10 handles case-insensitive
  PDF/CBZ collisions within one batch but not existing files.
- Source deletion failures should affect automation exit status or use a separately
  documented best-effort mode.
- Preserve relative folder structure while preventing path alias collisions.

### CLI Contract Gaps

- `--verbose` is parsed but unused; implement defined diagnostics or remove it.
- Reject contradictory `--quiet --verbose`.
- Add `--overwrite`, `--skip-existing`, and machine-readable JSON results.
- Add `inspect INPUT`, `cache stats`, and `cache clear`.
- Accept API key absence until an actual PDF cache miss; PR #10 fixes CLI core routing,
  but desktop still preemptively requires a key for every pending PDF.
- Distribute tested platform CLI binaries with checksums in releases.

## Tauri Security Boundary

Severity: Critical defense in depth

References: `src-tauri/src/commands.rs`, `crates/baegun-core/src/validate.rs`

Renderer-controlled requests expose arbitrary source/destination/cache/debug paths and
an arbitrary `epubcheck_bin`, which can directly execute a chosen local program. A
compromised WebView could read/upload files, overwrite files, place sensitive output,
or execute programs.

Required redesign:

- Remove desktop-internal executable/cache/debug/remote-retention controls from IPC.
- Resolve trusted validator paths entirely in Rust.
- Treat every request as untrusted and canonicalize/validate paths.
- Authorize dialog-selected files/folders in backend state with opaque job IDs.
- Narrow Tauri capabilities and opener permissions to required commands/actions.
- Validate source signatures and destination authority in Rust.

## Desktop Functional UX

### Destination Preflight and Actions

The output field is only checked for nonempty text and can be stale, unwritable, or a
file. Conflicts are detected only within in-memory jobs. Preflight/create/write-test the
directory in Rust and resolve all conflicts before the first upload.

Associate each success with its actual output. Add per-row Reveal EPUB, Open in Reader,
Copy Path, and validation report. Remember the last successful directory independently
of the current editable field. Preserve output actions on validation warnings/failure.

### Queue Error Policy

Without structured error kinds, invalid credentials, quota exhaustion, service outage,
missing validator, or invalid destination are retried for every queued file. Stop or
pause on global/configuration errors and continue only file-specific failures.

Add Retry Failed, per-row retry, Retry Without Validation, and explicit next-run behavior
for files dropped during an active conversion.

### Window Lifecycle

- Closing the window can terminate conversion/cleanup. Intercept close requests and
  offer Keep Converting, Stop After Current File, and explicit Quit Now.
- Window shade requests 36 px despite a 620 px native minimum, then hides content even
  if resize fails. Temporarily change minimum size and confirm the result, or remove
  shading.
- Catch and serialize close/drag/shade failures and prevent overlapping shade actions.

### Settings

- Edit a draft settings copy with Save/Cancel; backdrop/Escape must not silently commit.
- Keep Include images independent and derive effective PDF request as
  `includeImages || comicMode`.
- Trim copied API keys before use.
- Allow backend environment credentials and cache-only PDF conversion without exposing
  the key.
- Expose no-cache/privacy controls, cache size/clear, and upload disclosure.

### Queue Clarity and Performance

- Build additions in one array assignment; current per-path copies are quadratic.
- Show parent folder/full path and planned output for same-basename inputs.
- Move output path joining, normalization, case behavior, and existence checks to Rust.
- Keep short row summaries; show bounded full diagnostics in a details dialog.
- Catch file/folder dialog and storage failures; degrade to session-only settings.
- Register essential progress listeners before enabling conversion.
- Decide whether drops during conversion become next-run jobs or are disabled.
- Use one Tauri drag event model/hit test for output-folder drops.

## Accessibility and Layout

### Dialogs and Focus

- Programmatically name dialogs with `aria-labelledby`/labels.
- A non-dismissible progress modal must not expose a fake "Close modal" backdrop.
- Trap and restore focus; define Escape behavior.
- Add viewport max width/height, border-box sizing, and internal scrolling.
- Make settings dismissal and progress cancellation semantically accurate.

Some changes belong in `system7-ui`; coordinate upstream rather than locally forking
component behavior.

### Progress

Add a polite live region and two-level progress: overall files plus current stage.
Use indeterminate OCR progress, elapsed time, cache state, and explicit "Stop After
Current File" wording until active cancellation exists.

### Keyboard and Controls

- Replace mouse-only disabled tooltips with persistent `aria-describedby` help.
- Add accessible names and visible focus to title-bar controls.
- Increase remove/dismiss/title pointer targets.
- Add selectable queue rows, roving focus, Delete/Backspace, Enter for details, and
  discoverable Ctrl/Cmd+O and settings shortcuts.
- Avoid a `<label>` containing both output input and unrelated Choose button.

### Data Table Semantics

The current system7-ui table uses separate header/body tables without reliable header
association. Use one semantic table with sticky header or explicit header IDs. Responsive
column changes must affect `<col>` definitions, not only cells.

### Responsive and Visual Polish

- Decide whether the app is desktop-only. Current minimum width is 860 px and the main
  breakpoint is 900 px, so responsive behavior covers only a narrow band.
- If small windows matter, lower the minimum and switch queue rows to cards/fewer columns
  below roughly 700 px.
- Add `box-sizing: border-box` to the viewport frame to avoid clipped borders.
- Coordinate update and ordinary notifications so they cannot overlap.
- Put update notices inside the themed root/provider and make actions wrap on narrow
  widths.
- Replace fixed-height notification offset assumptions with a flex stack upstream.
- Add document title/application metadata.

## CI, Release, and Distribution

PR #11 resolves tag/version mismatch gating when merged. Remaining work:

- Replace the in-app updater's permissive numeric parser with strict SemVer handling;
  malformed components currently become zero and prerelease-to-stable transitions can
  compare incorrectly. Cover malformed, prerelease, build metadata, and stable upgrade
  cases. PR #12 secures the release URL but does not change version comparison.
- Add Windows to CI before Windows release builds.
- Build, test, archive, checksum, and publish CLI binaries.
- Pin actions by full commit SHA.
- Scope release write permissions to only jobs that need them.
- Add Cargo/npm vulnerability audits.
- Publish checksums, SBOM, and build provenance.
- Reconcile updater-signing secrets/docs with the current notification-only updater;
  either remove dead claims or implement signed Tauri updating end to end.
- Add an action/workflow syntax linter and version-gate tests.

## Test and Benchmark Plan

### Core and EPUB

1. Failure-injection tests for atomic output and destination preservation.
2. XML parsing and epubcheck for adversarial OCR HTML/entities/metadata/resources.
3. Injectable Mistral base URL/client for upload/OCR/delete/retry tests.
4. Cache concurrency, semantic invalidity, permissions, symlinks, expiry, and eviction.
5. Property/fuzz tests for normalization, asset naming, cache-key framing, PDF strings,
   ZIP names, and natural ordering.
6. Reader smoke fixtures for covers, reflowable books, image-heavy books, and fixed
   layout in Thorium, Apple Books, Kobo, and a phone reader.
7. Reproducible-output tests under an explicit deterministic mode.

### CBZ

PR #10 covers natural order, malformed decoder input, traversal, symlink, duplicate
ComicInfo, metadata/RTL/cover/deleted pages, fixed-layout package strings, and local
conversion. Add:

- Encrypted entries, CRC corruption, absolute/UNC/backslash/NUL paths, non-regular modes.
- Entry/page/actual expanded byte/compression-ratio boundaries and forged ZIP metadata.
- Duplicate/case-normalized names, Unicode/legacy filename encodings, extreme counts.
- Mixed JPEG/PNG dimensions, EXIF orientation, unsupported formats, animation.
- epubcheck-backed fixed-layout fixtures and reader smoke matrix.
- Large archive peak RSS, byte/page progress, and mid-stream cancellation.

### Desktop

There are no frontend unit, component, accessibility, or end-to-end tests. Add coverage
for destination conflicts, validation partial success, global batch errors, settings
Save/Cancel, modal keyboard/focus, disabled explanations, same basenames, large queue
insertion, close/cancel/shade behavior, and widths at 860/700/480/320 px if supported.

## Product Features

High-value future features:

- Fast `inspect_input` for source type, pages, metadata, thumbnail, dimensions,
  direction, estimated output size, and warnings.
- Metadata editor with provenance, cover override, language, series, and direction.
- Contact-sheet page order/rotation/cover/spread editor for CBZ.
- Folder import with recursive preview and exclusion rules.
- Compatibility profiles for conservative, Apple Books, Kobo, and modern EPUB readers.
- Bounded batch concurrency after rate-limit and memory safeguards.
- Persisted/resumable queue and OS background completion notification.
- Internal EPUB validation and a readable conversion/validation report.
- Searchable comics through optional OCR transcript or accessible page descriptions,
  with explicit privacy/cost consent.
- EPUB `page-list` and original page labels for scanned PDFs as well as CBZ.

## Delightful Ideas

- **Contact-sheet desktop:** miniature paper sheets that can be reordered, rotated,
  marked as covers, or paired as spreads.
- **Spread assistant:** detect likely double-page scans and ask whether to keep, split,
  or center instead of guessing.
- **Series shelf:** sort queued issues by ComicInfo series/number and flag gaps/duplicates.
- **Privacy receipt:** state what stayed local, what was uploaded, whether deletion was
  confirmed, and what was cached.
- **Conversion audit slip:** list preserved, transcoded, skipped, rotated, suspicious,
  and validation-warning assets in the retro pressroom visual language.
- **Size forecast:** estimate EPUB size and compatibility transformations before work.
- **Open in reader:** launch Apple Books/default EPUB reader after success.
- **Optional pressroom sounds:** restrained mechanical start/page/completion sounds,
  off by default and honoring reduced-motion/sound preferences.

## Naming Direction

`MacDring` has high spelling, pronunciation, and platform-brand friction. `Baegun` is
distinctive once learned but has ambiguous pronunciation, weak product meaning, and
proper-name search competition.

Shortlist, subject to trademark/domain/app-store/package clearance:

| Name | Positioning | Preliminary concern |
|---|---|---|
| **Rasterleaf** | Best umbrella: raster/image material becomes book leaves; works for PDF and CBZ | Slightly technical; low preliminary exact project/package collision |
| **BoundPixel** | Friendly, memorable, strongest if comics/illustration lead | More image-centric than prose; low preliminary collision |
| **QuireMill** | Best quirky/editorial/retro pressroom identity | “Quire” pronunciation is not universal; low preliminary collision |
| **FolioMill** | Polished, broad publishing metaphor | Existing photography identity |
| **FolioFuse** | Energetic combination/conversion metaphor | Existing exact project use |
| **PageKiln** | Memorable transformation metaphor | Existing package/project use |
| **Panelbound** | Strong comic signal | Too narrow and existing comic-market uses |

Current recommendation: **Rasterleaf**, with the descriptive subtitle:

> Rasterleaf: PDF and CBZ to EPUB

Before renaming, search trademarks, companies, GitHub, crates.io, npm, app stores,
domains, and social handles. Treat the rename as a migration: binary/package names,
Tauri identifier, cache/settings, update channel, release automation, docs, icons, and
old-name redirects all need an explicit compatibility plan.

## December 2026 review

The review covered version 1.5.0 at `c03a985`. Check the drafts below before picking up any item in the earlier roadmap. Each section lists work that would remain after the proposed changes.

### Unmerged draft pull requests

These 53 drafts were open on 31 December. Start with source protection in #50, then check the other combinations below. Test the packaged app separately on each supported platform.

| Draft | Area | What it addresses |
|---|---|---|
| #51 | Cache | Private atomic cache writes, optional retention cap, cache stats/list/clear and write warnings |
| #52 | OCR images | Page-scoped image identity, byte validation, safe asset names and skipped invalid payloads |
| #53 | Chapters | Repeated-heading chapter detection and preservation of short final chapters |
| #54 | Remote files | Upload expiry, deletion confirmation and retry, pending cleanup records and warnings |
| #55 | Metadata | Tolerant generated metadata parsing, field bounds and XML cleanup |
| #56 | Service errors | Clear service failures, Retry-After handling and bounded retry after cut responses |
| #57 | Footnotes | EPUB footnote references, notes and back links |
| #58 | PDF pages | Page estimates, page selection, preview mode and cost estimates |
| #59 | Metadata | Reliable source precedence, junk filtering and stronger cover/title-page inference |
| #60 | Batch CLI | Resumable batches, dry-run OCR counts even with caching disabled, skip-existing, parallel jobs, JSON output, verbose diagnostics and symlink safety |
| #61 | Comic images | GIF, WebP, BMP, CMYK and rotated JPEG support with transcoding and warnings |
| #62 | Window layout | Usable queue at the minimum window size and corrected viewport borders |
| #63 | Page continuity | Joined running text, dehyphenation and conservative running-head removal |
| #64 | XHTML | HTML5 allowlist, inline MathML declarations and list item boundaries at the nesting limit |
| #65 | Notices | Update and result notices stay below dialogs, with background completion state and document titles |
| #66 | Validation | Bounded epubcheck time and output, process-tree termination and structured counts |
| #67 | Line layout | Verse, contents and address-line handling without changing wrapped prose |
| #68 | Queue details | Full book details, retry actions, failed counts and validated open/show-folder commands |
| #69 | Language | Explicit language precedence, BCP-47 validation and a Settings language selector |
| #70 | Desktop boundary | Narrowed renderer control over executables, paths and privacy settings |
| #71 | Settings | Save/Cancel drafts, no-cache control, privacy copy and storage error handling |
| #72 | Scene breaks | Three-star scene breaks rendered as thematic breaks |
| #73 | Mathematics | Superscripts, subscripts and MathML formulas with readable fallbacks |
| #74 | Output names | Unicode-safe EPUB names bounded by filesystem limits |
| #75 | PDF comics | Local extraction of simple scanned comic pages with OCR fallback |
| #76 | Captions | Figure and table grouping with semantic captions |
| #77 | PDF metadata | Subtitle, multiple creators, year and ISBN in EPUB metadata |
| #78 | API key | Desktop key moved to a private file with migration and narrow commands |
| #79 | Cover | Cover spine item emitted only when it is not already in reading order |
| #80 | Alt text | Conservative caption-derived image descriptions |
| #81 | Comic metadata | ComicInfo series, credits, genres, identifiers and folder navigation |
| #82 | Queue metadata | Resolved metadata display and cache-only correction of finished books |
| #83 | Cancellation | Active cancellation tokens, interruptible waits and desktop Cancel behavior |
| #84 | Spreads | Synthetic spreads and double-page center markers |
| #85 | Folder import | Recursive folder drops and native output-folder drop targeting |
| #86 | Output default | Output next to each source when no output folder is chosen |
| #87 | Broken comics | Skipped damaged images retain their original ComicInfo positions. Warnings distinguish unreadable pages from other entries |
| #88 | PDF strings | PDF Info byte decoding and XML-invalid character removal |
| #89 | OCR comics | Use the largest image supplied for a comic page and retain text when Markdown points to missing or earlier pictures |
| #90 | CBZ streaming | Disk spooling for large comic pages |
| #91 | Stylesheet | Reader-friendly CSS, RTL content and narrow-screen table wrapping |
| #92 | Navigation | Nested TOC, PDF page-list markers and accessibility metadata |
| #93 | Tables | Continuation tables joined across OCR page breaks |
| #94 | Security policy | Production CSP without development server allowances |
| #95 | Linux packages | Package descriptions, homepage, menu category and license file |
| #96 | Documentation | Installation, CLI, privacy and release documentation aligned with behavior |
| #97 | Updates | Bounded update requests and strict semantic version comparison |
| #98 | Scripts | Truthful no-op reporting and consistent usage errors |
| #99 | Notices | Generated third-party notices shipped with packages |
| #100 | EPUB output | Check HTML, images and language tags from OCR. Keep matching JPEG extensions when the bytes match. |
| #101 | Page breaks | Rejoin split sentences before packaging, including names and Japanese text. Keep Arabic questions separate from their answers. |
| #102 | Desktop layout | Keep the queue visible at the smallest supported size, with the update reminder inside the window. |
| #103 | Mixed queue | Convert CBZ files without a key and leave PDFs pending. Adding a key later processes only the remaining books. |

### Check the earlier fixes alongside these drafts

- Keep #103’s handling of mixed queues alongside #65’s update strip. On #103 alone at 1080 × 760 the update reminder intercepted a click on Convert CBZ Only. After dismissing it, the comic converted with one or two PDFs still pending. See D8 for cached PDFs.
- #102 overlaps #62 and #65. Use #62’s minimum-size layout and the row below the queue from #65 for temporary notices. The overlay in #102 covers the Status and Output columns after three drops. Keep #102’s update component mounted across window shading while hiding the message itself until the user restores the window.
- #101 and #63 both join page text. Use a single pass based on #63. Preserve the spelling of compounds used elsewhere in the book, keep notes and page anchors and require evidence before dropping a numbered line. A title can recur in later headers. Keep #101’s conversion test, Arabic question mark and support for small katakana. Test a name after an unfinished phrase alongside a signature on the next page, which must stay separate. Verify generated paragraphs as well as EPUB validity.
- #100 overlaps #52, #64, #69 and #89. Use one implementation for each task. Keep page-specific image maps from #52, the XHTML and MathML handling from #64, the language parser from #69 and text pages from #89. Carry over #100’s matching JPEG suffixes and its tests for notes, HTML, absent images and JPEG names. Check that a PNG named like a JPEG is still packaged as a PNG.
- In a three-page OCR comic, give the first page a picture, the second text referring to the first picture, and the third text with a link to a missing picture. Check for three chapters in order, exactly one picture and both passages of text. A book missing the last page can still pass EPUBCheck.
- Regenerate #99’s dependency notices after including #69. Keep the language-name mapping and underscore support. Test private-use tags, incomplete extensions and a malformed tag in ComicInfo. An invalid configured language should stop before conversion. An invalid detected value should let detection continue.
- Keep #50 when combining the comic changes. With #51–99 alone, a CLI request to write a book over its own CBZ replaced the source. With #50, identical paths, relative aliases, hard links and symbolic links all failed safely.
- Both #64 and #73 declare MathML in the manifest. Keep one copy of that logic and its tests. Route raw inline MathML through the sanitizer alongside generated formulas. Verify that a literal angle-bracket example outside a formula stays text.
- Preserve #48’s literal table substitution before #73 processes math. The two steps handle dollar signs at different points.
- Combine #49’s document information lookup with #88’s bounded string decoding. Retain the tests for bookmarks, incremental edits, protected files and UTF-16 in both byte orders.

### Remaining work by area

Each item identifies the relevant files, the current limitation, a proposed change and how to verify it. Check related drafts together.

#### Packaging, release and documentation

**P1. File associations and launch intake**

`src-tauri/tauri.conf.json`, `src-tauri/src/lib.rs`, `src/routes/+page.svelte`

- No file associations are declared, and opening a document does not reliably add it to the queue.
- Add PDF and CBZ associations with alternate rank, consume startup arguments, handle macOS open events, deduplicate paths and either forward second launches to one instance or document one window per file.
- Test cold and warm launches on each supported system and confirm Baegun does not become the default handler.

**P2. Capability contract test**

`src-tauri/capabilities/default.json`, `src-tauri/gen/schemas/acl-manifests.json`, `src-tauri/build.rs`

- The page invoked an opener command that the packaged capability did not grant.
- Resolve the generated ACL manifests in a test and assert that every plugin command called by the frontend is allowed for the main window. After #68, narrow the dialog capability to the open command.
- The test must fail when a disallowed command is introduced and pass for the commands used by the packaged app. See #68, #70.

**P3. CLI help and first-use disclosure**

`crates/baegun-cli/src/main.rs`, `README.md`

- Most conversion options have no help text, and normal output does not say that a PDF is uploaded.
- Add help for every argument and a concise privacy disclosure. Add upload progress only if the owner accepts the effect on scripted output.
- Review `--help`, convert one local CBZ and one cached PDF, and compare scripted stdout before and after. See #96.

**P4. Command line program in Linux packages**

`.github/workflows/`, `src-tauri/tauri.conf.json`

- The Debian and RPM packages install only the desktop program.
- Build the CLI for Linux in the release workflow and include it through the bundle file list.
- Install each package in a clean environment and run `baegun convert --help` plus a local CBZ conversion. See #95, #96.

**P5. Complete distribution license details**

`scripts/third-party-notices.mjs`, `src-tauri/THIRD-PARTY-NOTICES.txt`, `flatpak/`, `src-tauri/tauri.conf.json`

- The drafts add project and dependency notices, but the Debian copyright file is not DEP-5 and AppImage shared-library source details remain incomplete.
- Add a machine-readable Debian copyright file, inventory bundled LGPL libraries with source availability, and generate separate Rust dependency lists for each target.
- Inspect the Debian, RPM, AppImage and Flatpak outputs for complete notices and source information. See #95, #99.

**P6. Reader-first README and in-app license page**

`README.md`, `src/routes/+page.svelte`

- The README still leads with implementation detail, and shipped notices have no obvious in-app entry point.
- Order the README as install, use, document handling, license and build. Add an About page that displays or opens the shipped notices.
- A new reader should find installation and document handling on the first screen, and the About page must work in a packaged app. See #96, #99.

**P7. Release script contract**

`scripts/release.sh`

- A missing argument does not print usage, and a failure from the underlying release program can be lost.
- Validate arguments locally, print usage on errors and propagate the underlying exit status.
- Exercise no argument, an existing tag and a forced backend failure.

**P8. Flatpak listing metadata**

`flatpak/`

- The AppStream release entry lacks a description and screenshots.
- If a Flathub listing is intended, add release descriptions and representative screenshots.
- Validate the metadata and review the resulting listing. See #95.

#### CLI and batch

**B1. Mixed-failure exit precedence**

`crates/baegun-cli/src/main.rs`, `crates/baegun-cli/src/report.rs`

- The batch documentation describes the first failure in input order, while the implementation reports conversion failures before deletion failures.
- Define one precedence rule, apply it consistently and make the documentation match it.
- Exercise mixed conversion and deletion failures in both filename orders and assert the documented exit code. See #60.

#### Comics and fixed-layout EPUBs

**C1. Grayscale and maximum-size comic profiles**

`crates/baegun-core/src/comic_image.rs::prepare_page`, `ConvertConfig`, CLI and desktop Settings

- There are no comic-specific grayscale or maximum-dimension options.
- Add optional grayscale and bounded resizing after decode, preserve aspect ratio, never enlarge, retain alpha where needed and update viewport dimensions. Expose the options through CLI, Tauri and additive Settings fields.
- Test aspect preservation, no enlargement, transparency, memory bounds and old stored settings. See #61.

**C2. Broader local PDF comic extraction**

`crates/baegun-core/src/pdf_comic.rs`

- Local extraction falls back to OCR for Form XObject-wrapped pages, page rotation, embedded CMYK or EXIF JPEG, scanner compression formats and mixed page types.
- Support common wrappers and rotation, reuse safe image conversion where possible, report why a page fell back and consider hybrid local-plus-OCR handling for mixed files.
- Check that supported scans stay local. Explain when a page would need online OCR before sending it. See #61, #75, #88.

**C3. Fixed-layout OCR comics and selected assets**

`crates/baegun-core/src/normalize.rs::normalize_comic_to_rendered_book`, `crates/baegun-core/src/epub.rs`

- OCR comic mode remains reflowable, packages unused panel images and gives no warning when a page has only a tiny image. In a ten-page test, all ten pages survived, including a text-only fifth page, but the chapters referenced just nine of the 18 packaged pictures.
- Use OCR page dimensions for fixed-layout output, package only selected images, rewrite references accordingly and warn when the only image looks like a logo. Consider panel compositing only when reliable bounding boxes exist.
- Assert source and output page counts, valid references, no unused assets, clean epubcheck results and readable born-digital comics. See #75, #89, #92.

**C4. Complete ComicInfo policy and metadata**

`crates/baegun-core/src/cbz.rs`, `crates/baegun-core/src/epub.rs`

- The metadata draft leaves story, character, location, age-rating and scan fields unmapped, ignores nested ComicInfo files and does not honor all page hints.
- Map remaining fields to standard EPUB or subject metadata, define nested-file behavior, support page cover and double-page hints, add an explicit direction override and use conservative filename series parsing. Add a cover fallback from page types.
- Test nested metadata, missing front covers, RTL overrides, page hints, warnings and epubcheck output. See #81, #84.

**C5. Spread and older-reader robustness**

`crates/baegun-core/src/epub.rs`, generated `book.css`

- Spread metadata passes validation. Check whether older readers ignore `object-fit` or viewport-height sizing. Also check whether a wide single page can be mistaken for a spread.
- Add navigation landmarks and CSS sizing fallbacks, test real readers, refine spread detection and expose a spread policy or split override if needed.
- Exercise LTR, RTL, centered spreads, landscape pages and one- or two-page books in Apple Books, Kobo, Kindle and Thorium. See #84, #91.

**C6. CBZ streaming performance and failure handling**

`crates/baegun-core/src/cbz.rs`, `ImageAsset`, `ImageBytes`

- Disk spooling reduces peak memory, but the 32 MiB threshold is untuned, ZIP entries are read twice and low-disk and Windows behavior remain unverified.
- Benchmark the threshold, try buffered or single-pass packaging, fail early on spool creation or flush errors and bound temporary and debug storage. Coordinate spool cleanup with S1.
- Compare peak RSS and output bytes, inject low-disk failures, test Windows and cancel during streaming. See #90.

**C7. Broken-page policy and warning detail**

`crates/baegun-core/src/cbz.rs`, `ConvertSummary.warnings`, desktop book details

- The draft skips damaged pages by default, while the desktop shows only a warning count and first warning. Encrypted archives still receive a generic error.
- Add strict or skip-broken policy, expose full warnings, improve encrypted and empty-archive messages and cover multiple failures beyond the display cap.
- Strict mode must fail clearly, skip mode must produce a valid EPUB and the details dialog must retain every warning. See #61, #87.

#### Text, markup and navigation

**T1. Vertical Japanese writing**

`crates/baegun-core/src/normalize.rs`, `crates/baegun-core/src/language.rs`, generated stylesheet

- The Japanese fixture is horizontal. A Japanese language tag does not specify the writing direction.
- Add an explicit metadata or Settings signal, then apply vertical writing and ruby-aware typography only when requested.
- Horizontal Japanese must remain unchanged, and a vertical fixture must paginate and read correctly in supported readers. See #69, #91.

**T2. Table continuation limits**

`crates/baegun-core/src/normalize.rs`, `crates/baegun-core/src/epub.rs`

- The continuation draft handles matching HTML header rows only. Markdown pipe tables, differing header markup and exact row-level page markers remain open.
- Generalize header comparison, support pipe tables and preserve a page marker at the exact row where a table crosses a page.
- Keep equal body rows, reject same-page and text-separated joins and verify marker placement. See #64, #93.

**T3. Honest accessibility claims**

`crates/baegun-core/src/epub.rs`, `crates/baegun-core/src/normalize.rs`

- Alternative-text and accessibility-summary metadata are omitted because alt coverage varies, and sufficient access modes are omitted for mixed text-and-image books.
- Emit these claims only when coverage is universal, otherwise report the coverage gap without overclaiming.
- Compare declared features with actual alt text and reading modes across reflowable and fixed-layout fixtures. See #80, #92.

**T4. Printed page labels and fallback labels**

`crates/baegun-core/src/normalize.rs`, `crates/baegun-core/src/epub.rs`

- A page without a footer uses its physical index plus one, so a title page can be labeled `1` before roman front matter.
- Model printed labels separately from physical indexes and use position-only labels for unnumbered pages.
- Verify title, roman and arabic sequences in both page markers and `page-list`. See #63, #92.

**T5. Chapter title normalization**

`crates/baegun-core/src/normalize.rs`, `crates/baegun-core/src/metadata.rs`

- Section-level chapters retain their original H2 inside the chapter document, and a no-heading letter receives the fallback title `Document`.
- Promote the selected chapter heading to H1 and use resolved metadata for the fallback book title.
- Compare heading hierarchy, navigation entries and the letter title after conversion. See #53, #59, #82.

**T6. Preserve OCR hyperlinks**

`crates/baegun-core/src/normalize.rs`, `OcrPage.hyperlinks`

- Hyperlinks are parsed from OCR pages and then discarded.
- Carry safe links through normalization and the HTML5 allowlist, with explicit handling for internal and external targets.
- Test valid, relative, unsafe and malformed URLs and run epubcheck on the result. See #64.

**T7. Keep the last columns of wide tables readable on a phone**

- In the stylesheet generated by `crates/baegun-core/src/epub.rs`, the thirteen-column German membership table still occupies 335 CSS pixels at both 390 and 320 pixels in WebKit. With 40-pixel margins, November and December disappear off the smaller screen. The three-column expenses table fits at both sizes.
- Try a scrollable region for wide tables in readers that support it. For paginated readers that intercept swipes, test splitting wide tables into smaller groups with repeated row headers. Keep numbers and their labels together. Preserve the underlying reading order.
- Verify all twelve months and amounts at 320, 390 and 600 pixels, increased text sizes, keyboard navigation and right-to-left reading. Check that the expense table still paginates and that the repeated year-end total appears only once. Related drafts #91 and #93.

#### Metadata

**M1. PDF Info and XMP breadth**

`crates/baegun-core/src/metadata.rs`

- The encoding draft scans uncompressed Info dictionaries. Check for missed metadata in compressed object streams, incremental updates and structured XMP.
- Reuse bounded object-stream parsing, honor the last Info dictionary, parse real XMP packet boundaries and cover dates, publisher fields and encoding edge cases.
- Add compressed, incremental, XMP, escaped-key and odd-length UTF-16 fixtures. See #49, #59, #77, #88.

**M2. Typed multiple creators**

`crates/baegun-core/src/models.rs`, `metadata.rs`, `epub.rs`, CLI and Tauri types

- Generated author arrays are flattened into one string and later split with heuristics that can confuse separate people with inverted names.
- Carry a typed creator list through core, CLI, Tauri and the editor, with serde defaults and cache compatibility.
- Test multiple authors, inverted names, old cache entries and old desktop settings. See #55, #77, #82.

**M3. Optional metadata-derived output names**

`crates/baegun-cli/src/main.rs`, `crates/baegun-core/src/output.rs`, desktop Settings

- The default output name remains the input stem for script compatibility, and there is no opt-in to use resolved metadata.
- Add an opt-in title-derived name with sanitization, filesystem bounds and collision handling.
- Test Unicode, path separators, reserved names, empty titles and same-title collisions. See #74, #82.

**M4. Custom language tags and typography**

`src/routes/+page.svelte`, `crates/baegun-core/src/language.rs`, generated stylesheet

- Settings offers common languages but no custom BCP-47 tag, and hyphenation is not configurable per chapter.
- Allow a validated custom tag and add language-driven typography only after reader support is established.
- Test invalid tags, old settings, screen-reader language output and hyphenation in target readers. See #69, #91.

**M5. PDF series metadata**

`crates/baegun-core/src/metadata.rs`, `mistral.rs`, `cache.rs`, `epub.rs`

- ComicInfo series support is drafted, but PDF series metadata is not modeled and the generation prompt does not request it.
- If wanted, add series consistently to the prompt, schema, cache and EPUB collection metadata, and state the token-cost effect.
- Verify old cache compatibility, collection output and prompt cost. See #77, #81.

**M6. Control generated metadata network use**

`crates/baegun-core/src/metadata.rs::resolve_llm_metadata`, CLI and desktop Settings

- Metadata generation runs when any requested field is missing, and description and subjects cannot be supplied directly, so nearly every PDF sends text to the chat service.
- Add an explicit local-only or disable-generation option, allow the missing fields to be supplied or narrow the request condition, and disclose the behavior before conversion.
- Disabled generation must make no metadata request, cached rebuilds must still work and the privacy copy must match. See #59, #82.

#### Service, cache and cancellation

**S1. Finish active cancellation**

`crates/baegun-core/src/cancel.rs`, `mistral.rs`, `normalize.rs`, `epub.rs`, `validate.rs`, `src-tauri/src/commands.rs`

- The cancellation draft stops between stages, but blocking HTTP requests and inner normalization, packaging and validation loops cannot yet be interrupted.
- Use cancellable request transport, check cancellation inside asset loops and terminate validation subprocesses while preserving cache and remote-cleanup behavior.
- Cancel during upload, rate-limit waits, normalization, packaging and validation, then assert bounded latency, no partial destination and a cleanup attempt. See #66, #83.

**S2. Upload filename privacy**

`crates/baegun-core/src/mistral.rs::upload_pdf`

- The local source filename is sent to the OCR service.
- Use a generic upload name or make the choice explicit, balancing filename privacy against service-log readability.
- Inspect the multipart request and update the privacy documentation.

**S3. Cache reuse across page selections**

`crates/baegun-core/src/cache.rs`, `pages.rs`, `mistral.rs`

- A preview stores only its selected pages under a different key. Check whether a later full conversion pays for those pages again.
- Store per-page entries or merge a cached subset into a later full request.
- Convert a preview and then the full book, assert that only missing pages are requested and confirm old cache keys still work. See #51, #58.

**S4. Pending remote cleanup controls**

`crates/baegun-core/src/remote.rs`, `crates/baegun-cli/src/main.rs`, desktop startup and quit paths

- Pending remote IDs are retried only during a later online conversion, with bounded IDs per run.
- Add an explicit cleanup command and optional startup or quit retries without removing the existing bounds.
- Restart without converting, verify retry limits and confirm deletion status and warnings. See #51, #54.

**S5. Useful cache entry details**

`crates/baegun-core/src/cache.rs`, CLI `cache list`

- Cache listing exposes hashes, size, time and kind but not the book title or page count.
- Derive a safe summary from cached JSON or add a `cache show` command without changing the cache format.
- Confirm corrupt entries fail safely and private content is not exposed beyond the requested summary. See #51.

**S6. Warnings in quiet mode**

`crates/baegun-cli/src/main.rs`, CLI result reporting

- Quiet mode suppresses warnings as well as ordinary output.
- Send warnings to stderr in quiet mode or add a dedicated warning control, then document the contract.
- Compare success and failure output in quiet mode and verify existing scripts. See #51, #54, #56, #60.

**S7. Desktop page selection and per-file progress**

`src/routes/+page.svelte`, `src-tauri/src/commands.rs`, `src/lib/types.ts`

- The desktop accepts page-selection fields but exposes no preview or page-range control, and it lacks per-file elapsed time and cost.
- Add the controls and show per-file progress alongside the existing queue estimate.
- Verify selection, cache keys, cost estimates and layout at the minimum window size. See #58, #82.

**S8. Optional structured OCR metadata**

`MistralOcrResponse`, `crates/baegun-core/src/metadata.rs`, `cache.rs`

- Metadata normally requires a separate chat request, and the OCR response model does not retain structured annotations.
- Add an explicit opt-in for annotated OCR, map the schema and maintain cache compatibility without duplicating the chat call.
- Unannotated requests must remain unchanged, annotated responses must populate metadata and old caches must remain readable. See #55, #56.

#### Desktop and accessibility

**D1. Update-check control**

`src/routes/+layout.svelte`, desktop Settings

- The packaged app checks for updates at startup with no user switch. A release-page notice may also be unhelpful for Flatpak users.
- Add an opt-out or honor a system no-background-network preference, adapt Flatpak behavior and add a manual Check now action.
- Disabled checks must make no request, enabled checks must still work and Flatpak must show only actionable notices. See #96, #97.

**D2. Release notes in the update notice**

`src/routes/+layout.svelte`, `UpdateInfo.notes`

- Release notes are fetched and then discarded.
- Clean generated notes into a short accessible summary and show at most three items.
- Test long, malformed and empty notes at the minimum window size. See #65, #97.
- Keep the update component mounted while the window is shaded. In #65, mounting it again after restoring the window loses a pending update because the daily check has already run. Hide the strip while shaded, restore it with no extra request and verify that dismissing it prevents it from coming back.

**D3. Stable settings during a run**

`src/routes/+page.svelte`, `persistSettings`

- Output, API key and Settings can change during a run, and later files read the live values.
- Snapshot conversion settings at run start or lock those controls until the run ends.
- Change each setting mid-run and confirm every queued file uses the same snapshot.

**D4. Native keyboard behavior**

`src/lib/`, `system7-ui` buttons and queue controls

- A WebKit run skipped buttons during keyboard navigation. Try the same navigation in Tauri with Full Keyboard Access off.
- Verify native behavior and fix tab order or focus handling in the shared component if reproduced.
- Test Tab, Shift+Tab, Enter, Space and screen-reader focus with native window chrome. See #62, #68.

**D5. Native drag coordinate handling**

`src/routes/+page.svelte`, Tauri drag-drop handler

- Review drag coordinates were CSS pixels while native positions may be physical pixels. Check whether a folder dropped on the output field misses the target on Retina screens.
- Use one documented coordinate system for native drag hit testing.
- Test folder and output drops on Retina and non-Retina displays and with moved windows. See #85.

**D6. Queue cover thumbnails**

`src/routes/+page.svelte`, `src/lib/types.ts`, conversion summary

- Queue rows have no cover preview, so comic inspection requires opening the finished EPUB.
- Return a bounded thumbnail from the backend or read it lazily from the EPUB without retaining full page assets.
- Test large queues, broken outputs, accessible alt text and the minimum window size. See #68, #82.

**D7. Drag finished EPUBs out of the window**

`src/routes/+page.svelte`, Tauri drag-out API

- There is no drag-out action for a finished EPUB.
- Add native drag-out with a file icon and only for authorized completed outputs.
- Drag to the file manager, cancel the drag and confirm unfinished jobs expose no file. See #68, #70.

**D8. Keep local books available when a PDF needs a key**

- #103 lets local comics run but still blocks all PDFs when no key is configured. In WebKit, the desktop command converted a five-page paper from its cache with no key configured. In `src/routes/+page.svelte`, distinguish a cached book from a book that still needs OCR.
- Let people convert eligible books and explain which PDFs still need a key. Respect the OCR cache setting. Keep the blocked rows pending and exclude them from completion counts. Preserve the local PDF comic path from #75 and the output rules from #86.
- Test a comic with an uncached PDF in both orders. Add a cached paper and repeat with caching off. Check for zero uploads without a key. After adding a key, convert the remaining rows once without rewriting the completed books. Use the local cache probe from #60 with the settings from #71. If the input changes after the check, a cache-only conversion from #82 must fail without uploading the changed file, even if a key has since become available. Verify with #51, #75, #78 and #86.
- In a local trial, the window showed which PDF was waiting and estimated the cost of that file alone. A cached paper and a comic converted without a key. Replacing the paper after the estimate produced a cache miss without an upload. Keep the existing 512 MiB estimate limit in mind and measure repeated reads of large files before expanding the check.

**D9. Share notification layout across desktop apps**

- In `system7-ui`, provide a notification area that participates in normal layout. #65 compensates for fixed positioning inside this app.
- Check three notices plus an update reminder, dismissal, a settings dialog, reduced motion and resizing down to 860 × 620. Keep the queue headings, primary action and modal controls visible and clickable.

### Questions for the owner

1. Which maintainer name and address should the Linux package metadata use?
2. Should the Linux menu category remain Utility or use Productivity?
3. Should the unused updater archives remain attached to releases?
4. Should the minimum macOS version change from 10.13 to 11.0?
5. Should the startup update check be optional, and should Flatpak show the notice at all?
6. Should CLI output announce uploads, or must scripted output remain unchanged?
7. Should AppImage LGPL notices be completed before the next release?
8. Should Baegun register for PDF and CBZ files, and should a second launch reuse one window?
9. Is a private credential file acceptable for the desktop API key, or is an OS keychain required?
10. Should the OCR cache have a default size or age limit, and what should they be?
11. Should annotated OCR metadata be offered as an opt-in despite its added per-page charge?
12. Should uploads use a generic filename to keep local filenames private?
13. Should WebP pages pass through unchanged or be transcoded for older readers?
14. Should damaged comic pages be skipped by default, or should strict rejection be the default?
15. Should PDF comic mode support hybrid local and OCR handling for mixed pages?
16. Should spread policy and double-page splitting be user-adjustable?
17. Should output filenames optionally be derived from resolved title metadata?
18. Should PDF series metadata be supported alongside ComicInfo series?
19. Is a Flathub listing a current goal?
20. Should quiet mode still emit warnings on stderr?
21. Should generated metadata chat be optional for privacy and cost control?
