# Nuclear Downloader

[![CI](https://github.com/HoodedBandit/nuclear-downloader/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/HoodedBandit/nuclear-downloader/actions/workflows/ci.yml)

A Windows desktop app for downloading video and audio from YouTube, X, and other
sites supported by yt-dlp. Paste a link, choose the items, format, and quality,
then download to your chosen folder.

**Pulse Direct** gives each output its own row. Save a video
and a separate audio file from the same link without adding the link twice.

[Download the latest release](https://github.com/HoodedBandit/nuclear-downloader/releases/latest) ·
[Changelog](CHANGELOG.md) · [Documentation](docs/README.md) ·
[Report a bug](https://github.com/HoodedBandit/nuclear-downloader/issues/new/choose) ·
[Support the project](https://ko-fi.com/hoodedbandit)

![Pulse Direct with the inline output controls expanded](docs/screenshots/pulse-direct.png)

The screenshot shows the desktop interface with sample downloads.

## Download and run

**Target platform: Windows 11 x64.** Windows on ARM64 is not supported.

1. Open [GitHub Releases](https://github.com/HoodedBandit/nuclear-downloader/releases).
2. Choose the **x64 setup executable** for an installation, or the **x64 portable
   ZIP** and extract the entire archive into one folder.
3. Launch Nuclear Downloader. Paste a link, review its media, and add it to the queue.
4. Choose the output folder, format, and quality, then start the download.

Release bundles include the downloader and media tools. Using the app does not
require Node.js, Rust, or a command prompt. Microsoft Edge WebView2 is required
for the native window. The app's interface is embedded in its executable; it
does not run a public website or require a browser tab.

Keep the portable app and its adjacent tools together. A loose `nuclear.exe`
needs those tools or an authenticated managed runtime. The installed app can
check for published updates and hand off to a verified installer.

Official downloads, version numbers, and artifact-specific validation are listed
on the [latest release](https://github.com/HoodedBandit/nuclear-downloader/releases/latest).
Use the setup executable for a normal installation or the portable ZIP for a
self-contained folder. The Windows installer is not Authenticode-signed;
authenticated update manifests and SHA-256 checksums protect the updater path.

## Features

- Single videos, supported playlists, and individual media from multi-video posts.
- MP4, MKV, and WebM video; MP3, FLAC, WAV, AAC, and Opus audio.
- Light, Dark, and System appearance options, saved across restarts.
- Status filters, search, batch selection, compact rows and a live transfer graph.
- Per-item format and quality choices; click a prepared file title to rename it,
  including while it is waiting behind active downloads.
- Progress, speed, ETA, conversion status, cancellation, and explicit retry.
- Saved queues and recent operation history across restarts. Interrupted work stays
  paused until you choose to retry.
- Collision-safe output names that preserve files already in the destination.
- Optional browser cookies or a `cookies.txt` file for content your account can access.
- Settings brings together download access, runtime health, app/tool updates,
  redacted diagnostics, and detailed session errors.
- A red Settings notification dot marks new errors and clears automatically when
  Settings opens. Main-screen messages stay brief.

Five downloads can run concurrently, with one inspection and one explicit WebM
conversion at a time. Large queues use virtual rows and playlists use pages to
keep the interface responsive.

## What changed in 0.8.3

Paste a URL and press Enter when the window opens. The app can hold one
pending link while verifying the tools. If the destination is unavailable,
choose a writable folder to finish adding the inspected link.

Temporary media stays under local app data when the destination is on that
volume. On other volumes a temporary directory next to the output allows
an atomic final move. Cleanup removes the directory only if the app marked
it and no other files or downloads remain.

Large queues save faster. Repeated clicks on Download or Cancel All now
share work already in progress. For MP4 and WebM, the app checks the actual
media streams and reuses compatible tracks to avoid unnecessary conversion.

**Before upgrading**, back up your app data if you might need to go back.
Version 0.8.3 reads existing queues. Older versions cannot read the compressed
queue files that 0.8.3 may write for large queues.

## What changed in 0.8.1

- Keep **Add link** and search focus outlines inside their controls. Keyboard
  navigation now keeps the focused queue action below the column headings.
- Keep playlist entries, output settings and buttons visible when a playlist
  or channel has a long name.
- Keep the Settings header and close button visible when sign-in controls
  are open. Hover over a shortened file name to see the full name.
- Fit filename errors, video height warnings and folder errors within compact
  rows and the footer.
- Keep the transfer graph clear of its speed readout and queue filters in
  wide or short windows.

See the [changelog](CHANGELOG.md) and [frontend ownership map](docs/frontend-ownership.md).
Each release lists its automated checks and remaining manual qualification work.

## Build from source

The source is available under the repository's [license](LICENSE); it is not
open-source. Development requires:

- Windows 11 x64 and PowerShell 7.
- Node.js **22.23.1** and npm **10.9.9**.
- Rust **1.94.1** through rustup, plus Visual Studio Build Tools with the C++ workload.
- Microsoft Edge WebView2; Python 3 for architecture and source-review checks.

From the repository root:

```powershell
pwsh -NoProfile -File .\scripts\fetch-sidecars.ps1
cd nuclear-app
npm ci
npm run tauri dev
```

The fetcher verifies the exact inputs recorded in
[`sidecars.lock.json`](nuclear-app/src-tauri/sidecars.lock.json). Third-party
executables are not stored in Git.

| Tool             | Current source pin |
| ---------------- | ------------------ |
| yt-dlp           | 2026.08.19         |
| FFmpeg / ffprobe | 8.1                |
| Deno             | 2.9.2              |

See [developer setup](docs/quickstart.md) for local builds and
[testing](docs/testing.md) for the complete checks, isolated renderer profiles,
visual comparisons, performance measurements, and native acceptance.

For a packaged local Windows GUI, use the single guarded command in
[local packaged build](docs/local-packaged-build.md). It creates a unique owned
target directory and a receipt for the exact executable, installer, and sidecar
bytes. A plain `cargo build --release` does not produce a qualified packaged GUI.

## Code and contribution guide

| Area                                        | Starting point                                                                                                        |
| ------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| Page composition and lifecycle wiring       | [`+page.svelte`](nuclear-app/src/routes/+page.svelte)                                                                 |
| Frontend state, controllers, and components | [Frontend ownership map](docs/frontend-ownership.md)                                                                  |
| Rust commands and application wiring        | [`lib.rs`](nuclear-app/src-tauri/src/lib.rs)                                                                          |
| State, lifecycle, downloads, and updates    | [Backend ownership map](docs/backend-maintainability.md)                                                              |
| Behavior and regression obligations         | [Feature checklist](docs/backend-feature-preservation.md) and [frontend baseline](docs/frontend-behavior-baseline.md) |
| Method reviews and architecture rules       | [Review ledger workflow](docs/backend-method-review-schema.md)                                                        |
| Candidate construction and publication      | [Release process](docs/release-process.md)                                                                            |

Bug reports should include the app/runtime version, source site, selected
format/quality, reproduction steps, and redacted error details. Never attach
cookies, tokens, account credentials, or private media links. See
[CONTRIBUTING.md](CONTRIBUTING.md) before proposing code changes.

## Site support and responsible use

Site support follows yt-dlp and can change when a site changes. Login-required,
private, or region-restricted media may require valid cookies and may still be
unavailable. Supporting an extractor does not guarantee every link will work.

Use the app only for content you have the right to access and download, in
accordance with applicable laws and platform terms. Do not use it to infringe
copyright or bypass access controls you are not authorized to bypass.

## License

All rights are reserved. You may not use, copy, modify, or distribute the source
without explicit written permission from the author. See [LICENSE](LICENSE).
