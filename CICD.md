# CI/CD

Baegun ships GitHub Actions workflows for continuous integration and for cutting
desktop releases. CI runs on every pull request and on pushes to `main`; releases
are produced by pushing a version tag. Everything works with **no secrets
configured** — code signing and notarization are optional and only kick in when
the relevant secrets are present.

**Mac jobs.** GitHub has few Mac machines, so the Mac jobs run only for releases and
when started by hand (`gh workflow run ci.yml --ref <branch>`). On pull requests and
pushes to `main` they are skipped.

## Workflows
| Workflow | Trigger | Purpose |
| --- | --- | --- |
| `.github/workflows/ci.yml` | PRs + pushes to `main` (without the Mac jobs), manual dispatch | Type-check and build the SvelteKit frontend, run `cargo fmt`/`clippy`/`test` across the workspace, then build and try out the Linux packages. |
| `.github/workflows/release.yml` | Pushing a `v*.*.*` tag | Build the Tauri desktop bundles for macOS, Linux, and Windows and attach them to a GitHub Release. |
| `.github/workflows/zai-code-review.yml` | Pull requests that are not drafts | Have an automated review posted to the pull request. It runs only while `GOODPROMPT_API_KEY` is set; drafts are skipped. |
| `.github/dependabot.yml` | Weekly | Propose updates of the GitHub Actions, the npm packages and the Rust crates as pull requests. |

## Continuous integration (`ci.yml`)

The CI workflow has two parallel jobs, then builds the Linux packages:

- **Frontend (check & build)** — installs npm dependencies with `npm ci`, runs
  `npm run check` (`svelte-kit sync` + `svelte-check`), then builds the frontend.
  Note that `npm run build` in this repo chains `npm run verify` (which runs
  `svelte-check` *and* `cargo test --workspace`), so the job calls `npx vite build`
  directly to keep this job to a pure frontend build — the Rust suite is covered by
  the `rust` job.
- **Rust (fmt, clippy, test)** — runs on a Linux + macOS matrix, on macOS only
  when started by hand: Linux covers
  the cross-platform workspace (after installing the Tauri Linux system
  dependencies, webview + GTK), while macOS covers the
  `#[cfg(target_os = "macos")]` accent color path (`objc2-app-kit`), which never
  compiles on Linux. Each job builds the frontend into `build/` first (because
  `tauri::generate_context!` embeds it at compile time), then runs
  `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  and `cargo test --workspace`. `Swatinem/rust-cache` caches the cargo build between
  runs.
- **Linux deb, rpm and AppImage** and **Linux rpm check and Flatpak** build the
  `.deb`, the `.rpm` and the AppImage, install the `.rpm` in clean Fedora and
  openSUSE containers (`scripts/test-rpm.sh`), take a library out of the
  AppImage that has to come from the system
  (`scripts/appimage-system-libraries.sh`), repack the `.deb` as a Flatpak
  (`scripts/build-flatpak.sh`), and start it on a virtual screen
  (`scripts/test-flatpak.sh`).

Baegun is a Cargo workspace (`crates/baegun-core`, `crates/baegun-cli`,
`src-tauri`), so the cargo steps use `--workspace` to cover every member.

Since Baegun is built on **Tauri v2**, the Linux build needs the
`libwebkit2gtk-4.1-dev` package (the 4.1 series). Tauri v1 projects use `-4.0-dev`
instead.

### Running CI checks locally

```bash
# Frontend
npm ci
npm run check
npx vite build        # pure frontend build (npm run build also runs cargo test)

# Rust (run from the repository root)
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On Linux you also need the Tauri system dependencies listed in `ci.yml`
(`libwebkit2gtk-4.1-dev`, `build-essential`, `libxdo-dev`, `libssl-dev`,
`libayatana-appindicator3-dev`, `librsvg2-dev`, etc.).

## Releases (`release.yml`)

To cut a release, the version has to be the same everywhere before the tag
exists. The workflow refuses a tag that differs from the version in
`Cargo.toml`, `package.json` or `src-tauri/tauri.conf.json`:

```
git tag v1.2.3
git push origin v1.2.3
```

Or use the helper, which bumps the version everywhere it's declared
(`package.json` and its lock file, `src-tauri/tauri.conf.json`, the workspace
`Cargo.toml` and `Cargo.lock`) and the README, then commits, creates the
tag and, with `--push`, pushes both:

```
scripts/release.sh 1.2.3 --push
```

Add the release to `CHANGELOG.md` yourself before tagging; neither the helper
nor the workflow does that.

The workflow:

1. **Creates a draft GitHub Release** named `Baegun v1.2.3` with auto-generated
   release notes. Tags containing `-` (e.g. `v1.2.3-rc.1`) are marked as
   pre-releases.
2. **Builds the desktop bundles** with `tauri-apps/tauri-action@v1` across a
   four-way matrix and uploads each artifact to the draft release:
   - macOS Apple Silicon (`aarch64-apple-darwin`) — `.dmg`, plus a
     `.app.tar.gz` archive that belongs to an updater. Baegun has no updater;
     the app only links to the release page.
   - macOS Intel (`x86_64-apple-darwin`) — the same two files
   - Linux (`ubuntu-22.04`) — `.deb`, `.rpm`, `.AppImage`
   - Windows (`windows-latest`) — `.msi` / `.exe`

   A further job takes the Linux packages from the draft, installs the `.rpm`
   on Fedora and openSUSE, replaces the AppImage with one that leaves the
   system's libraries out, and adds the `.flatpak`.

   The `bundle.targets` in `src-tauri/tauri.conf.json` is `"all"`, so each runner
   produces every installer format native to its platform.
3. **Publishes the release** (flips it from draft to published) once all build
   jobs succeed. If a build fails, the release stays a draft so nothing
   half-built is published.

Builds are **unsigned** unless the optional signing secrets below are configured.
An unsigned macOS app still runs, but users will see Gatekeeper warnings;
add the Apple secrets later to enable notarization without editing the workflow.

## Secrets

All secrets are **optional** — the workflows build and release successfully
without any of them. They only enable code signing and notarization.

| Secret | Used for |
| --- | --- |
| `APPLE_CERTIFICATE` | Base64 of the Apple Developer ID signing certificate (.p12). |
| `APPLE_CERTIFICATE_PASSWORD` | Password for the .p12 certificate. |
| `APPLE_SIGNING_IDENTITY` | Signing identity name (e.g. `Developer ID Application: …`). |
| `APPLE_ID` | Apple ID used for notarization. |
| `APPLE_PASSWORD` | App-specific password for that Apple ID. |
| `APPLE_TEAM_ID` | Apple Developer Team ID. |
| `TAURI_SIGNING_PRIVATE_KEY` | Nothing today. It would sign updates for Tauri's updater, which Baegun does not have. The workflow only passes it on when it is set. |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Nothing today, as above. |

`GITHUB_TOKEN` is provided automatically by GitHub Actions; you do not need to
create it.
