# Changelog

## Unreleased

- The Debian and RPM packages describe Baegun properly, carry its licence and
  appear under Office and Utilities in application menus.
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
