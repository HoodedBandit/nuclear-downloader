# Changelog

## v0.8.3 - 2026-12-30

- Paste a link and press Enter as soon as the window opens. A pending link
  stays in memory until the tools are ready. Cancel keeps the URL editable.
- Verify up to four tools concurrently. Startup reads their pinned versions
  after integrity checks. The Settings recheck still runs each program.
- Inspect links while the destination is being validated. Choose a new
  folder if necessary without repeating an inspection.
- Stage transfers privately on the app data volume. On a different volume,
  retire the temporary directory when the last job finishes. Preserve
  unmarked directories and unrelated files during recovery.
- Save large queues faster and share active work when Download or Cancel All
  is pressed repeatedly. Retry cleanup when a cancelled process still has
  a temporary file open.
- Verify media before publishing a file. Reuse compatible MP4 and WebM tracks
  and convert incompatible audio without discarding other language tracks.
- Read existing queues and compress large saves when space savings justify it.
  Back up your app data before upgrading if you need to return to an older
  version. Older versions cannot read compressed queue files.

## v0.8.1 - 2026-12-12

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

## v0.8.0 - 2026-12-12

**Pulse Direct** brings output controls into the download queue.

- Save video and audio from the same link. Open the sliders on a row and
  choose **Add output** to make another file with independent settings.
- Change the format, destination or video height for a single file or a
  selection. **New links** sets defaults for future additions.
- Choose a listed resolution or enter a maximum height. If a source omits
  resolution data, **Use Best** removes an inherited limit.
- Follow transfer speed over the last minute and filter by download status.
- Start with blue accents or switch to green in Settings. Choose a light,
  dark or system theme and adjust row density, thumbnails and the graph.

## v0.7.10 - 2026-12-11

Nuclear Downloader processed queue updates **about 41.7× faster** in our
1,000-item playlist benchmark. Median processing time fell from 3.79 seconds
to 91 milliseconds.

- Keep other downloads moving while a WebM conversion finishes.
- Save compatible WebM streams without re-encoding. Convert audio alone when
  the original video can be preserved.
- Review the output folder and cookie settings for each queued item.
- Keep selection in sync with filters, preserve pending format and folder
  edits, and restore large playlists more reliably after a restart.
- Improve cancellation, retries, quality choices, and runtime repair feedback.
- Update dependencies used for network requests, JSON, and ZIP archives.

## v0.7.9 - 2026-09-19

**Meet Clarity.** Nuclear Downloader has a completely new interface, a matching
dark theme, a new Nuclear icon, and a major cleanup underneath it all.

### A new everyday experience

- Rebuilt the window around a dedicated sidebar, clear download states, search,
  compact queue rows, focused actions, and consistent spacing and typography.
- Added Light, Dark, and System appearance options with persistent preferences.
- Replaced the app, window, taskbar, shortcut, and installer icon artwork.
- Moved advanced access settings, tool health, updates, diagnostics, and detailed
  session errors into Settings. Main-screen errors stay concise; the red Settings
  dot clears automatically when Settings opens, with no extra dismissal button.
- Restored single-click filename editing with focus/selection, keyboard
  activation, Enter/blur save, and Escape cancellation. Prepared waiting items
  can be renamed while other downloads are active. Failed drafts are retained.

### Refactor and reliability

- Separated session lifecycle/recovery, queue view state, filename editing, queue
  presentation, and typed error reporting. Removed retired UI implementations
  and obsolete page architecture exceptions without increasing size budgets.
- Reconciliation restores controls after transient connection failures while
  failed required subscriptions remain blocked. History survives recovery.
- Deduplicated errors by attempt; later failures notify again. Healthy tool
  refreshes no longer erase failed updates, and update progress ends correctly.
- Caught rejected folder, cookie, configuration, and diagnostic-save dialogs;
  cancellation remains a normal no-op that preserves existing settings.
- Made waiting-item filename changes atomic with worker claims, preserving queue
  order, operation identity, persistence, and rollback. Starts await pending edits.
- Added durable batch playlist admission and bounded background metadata work.
- Fixed download worker startup publication and simultaneous staging-root creation.
- Updated Rustls to 0.23.45 and its WebPKI dependency to 0.103.15, addressing
  [RUSTSEC-2026-0285](https://rustsec.org/advisories/RUSTSEC-2026-0285.html)
  detected by the release dependency gate.

### Verification

The isolated UI preview passed 236 frontend tests, 396 Rust tests, 31 browser
checks, type/lint/format/architecture gates, and native six-file download,
waiting-rename, and restart checks. One existing frontend skip and four ignored
Rust tests remain. Browser 150% scaling was emulated; native 150% Windows scaling
was not exercised. These preview results do not qualify rebuilt release bytes.
The official release pipeline independently builds, signs, verifies, and tests
the exact installer and portable artifacts. See the release notes for their
artifact-specific acceptance and any pending manual qualification.

## v0.7.1 - 2026-09-10

This release keeps the existing interface and workflows while separating their
ownership, closing several async races, and refreshing the bundled downloader.

### Corrected publication

Version 0.7.1 was republished from a new exact-byte candidate after fixing empty
optional rotation-key environment values that older 0.6 clients and the initial
0.7.1 client rejected. The corrected release also includes the queue scroll bounds
fix described below. The original publication and its hashes and receipts remain
archived historical evidence and do not qualify the replacement. All replacement
automatic, signature, source, asset, acceptance, and protected-publication
checks passed; the seven-case manual Windows qualification remains pending. The
maintainer reports that the local repaired 0.6 updater now works, and the
installed 0.7.1 executable independently matches the published installer. The
full seven-case qualification remains pending.

### Internal structure

- Gave each mounted page one resource owner for subscriptions, timers, observers,
  startup work, and operation waiters. Startup and reloads reject stale results;
  disposing the renderer leaves durable backend downloads running.
- Separated queue presentation and inspection, queue, runtime, app-update, and
  settings/diagnostics workflows from Svelte rendering. Extracted the existing
  header, settings, queue, dialogs, and diagnostics into typed components.
- Split StateStore commands into queue, operation, and maintenance modules;
  separated process supervision from output reading/draining and staging from
  final-output resolution and destination publication.
- Preserved the existing screens, labels, controls, keyboard interactions,
  concurrency limits, encrypted journal schema, and explicit retry policy.

### Fixes

- Prevented late subscription/snapshot/waiter results from affecting a replacement
  page or leaving renderer resources behind.
- Rejected stale queue events and prevented delayed filename-save results from
  clearing a newer edit or saving another row's draft.
- Made cancellation tolerate an operation completing or being dismissed during
  the cancellation request, while retaining errors for truly missing live work.
- Kept cancellation during yt-dlp or FFmpeg startup distinct from a launch
  failure, so Cancel All does not leave a cancelled download in an error state.
- Removed a redundant metadata request when adding links. Inspection now uses one
  bounded pass; observed extractor timings are documented without claiming a
  universal Add-button response time.
- Preserved exact child identity for multi-video X posts and playlist entries
  through selection, queueing, retry, and output validation. Fixed cancellation
  winning immediately before playlist admission.
- Updated the pinned yt-dlp runtime from `2026.07.04` to `2026.08.19`, resolving the
  reproduced YouTube HTTP 403 for the reported Best/MP4 download. Deno and FFmpeg
  versions are unchanged.

### Validation and maintenance

- Added repeatable renderer workflow cases, exact pixel/geometry/control/focus
  comparisons, and source inventories with explicit ownership maps.
- Recorded matched 1/100/1,000-item performance comparisons and two-hour backend
  and renderer lifecycle soaks for the structural candidate. Later fixes have
  separate regression evidence; earlier qualification does not transfer to them.
- Added regressions for the confirmed races, inspection behavior, media identity,
  and stale runtime detection. The latest runtime correction passed 332 Rust tests;
  the preceding inspection fix passed 188 frontend tests, 11 renderer workflows,
  and 60 browser-emulated visual comparisons.

See the [documentation index](docs/README.md) for source-bound evidence and the
remaining manual qualification work. Version 0.7.1 is public from its verified
exact-byte candidate; its seven-case manual Windows qualification remains
pending. The maintainer's successful YouTube retry is useful real-app evidence,
not complete installer, cookie, controlled-site, or signed-update acceptance.

## v0.6.0 - 2026-09-05

Nuclear Downloader 0.6.0 is a quiet kind of big release. The app should still
feel familiar, but almost everything behind the window has been rebuilt to be
steadier, safer, and much easier to trust when a download goes sideways.

### A smoother everyday experience

- Adding a link is reliable even if the window misses a backend event, and the
  URL box no longer brings up old browser-style history suggestions.
- Queue state, progress, retries, cancellation, and recovery now come from one
  authoritative Rust state model, so the interface stays honest after a reload
  or interrupted session.
- Cookie choices are captured per item, audio-only formats are disabled when a
  video has no audio stream, and startup problems are shown clearly without
  taking unrelated parts of the app down with them.
- Dialogs, labels, keyboard navigation, focus handling, and status messages have
  all had a careful accessibility pass.

### Much stronger under the hood

- Every downloader and conversion process is supervised as a Windows process
  tree, with bounded output, dependable cancellation, awaited cleanup, and
  useful redacted diagnostics when something fails.
- Downloads are staged beside their destination and published atomically without
  overwriting an existing file. Crash cleanup only touches directories the app
  can prove it owns.
- Queue settings and recent attempts survive restarts in a versioned,
  DPAPI-encrypted journal. Corrupt state is quarantined instead of being trusted
  or silently discarded.
- App and runtime updates now use exact signed manifests, bounded streaming,
  strict size and hash checks, safe rollback behavior, and a planned key-rotation
  path.

### A release process we can stand behind

- Windows x64 sidecars are locked to known hashes and verified before release
  builds. ARM64 is not supported in this release, and the documentation now says
  so plainly.
- The candidate and public release workflows build once, test those exact
  bytes, inventory every artifact, and publish without rebuilding.
- CI now covers formatting, linting, Svelte checks, frontend and Rust tests,
  strict Clippy, dependency and license policy, production audits, packaging
  contracts, and a sustained 1,000-row renderer performance test.

Thank you for using Nuclear Downloader—and especially for reporting the small,
annoying things. Those reports are what turned this from a cleanup pass into a
release that feels genuinely solid.

## v0.5.4 - 2026-07-15

This release focuses on predictable behavior under concurrent use, safer Windows file handling, and a more reproducible release pipeline.

- Prevented stale inspection results when URLs are replaced or cancelled quickly by making inspection single-flight and cancellation-aware.
- Made large playlists safer to import by deduplicating entries by source URL, enforcing a 1,000-entry inspection limit, and paging the selector in groups of 100 without unstable row identities.
- Fixed queued downloads so filename, format, directory, cookie, and other edits made before launch are honored; queued jobs now resolve the current global quality setting when they actually start.
- Protected completed downloads from accidental replacement across every output format with isolated staging, cancellation cleanup, atomic no-overwrite publishing, and automatic `(2)`, `(3)`, and later suffixes when names collide—even across concurrent jobs.
- Hardened filename generation for Windows reserved device names, reserved extensions, invalid characters, trailing dots or spaces, and UTF-16 path-length constraints.
- Stopped the development server from terminating unrelated processes that already own its port, made Tauri build-configuration overlays merge safely, and added CI gates for frontend checks, regression tests, formatting, Rust tests, and Clippy.

## v0.5.3 - 2026-07-13

- Rebuilt download lifecycle management around supervised jobs, idempotent cancellation, Windows Job Objects, coordinated shutdown, and queue-wide cancellation that waits for child processes to exit.
- Serialized WebM conversions to prevent concurrent FFmpeg transcodes from exhausting memory or CPU, with a visible waiting-for-conversion phase in the queue.
- Made URL inspection extractor-driven instead of guessing playlists from URL patterns, and fixed non-YouTube playlist entries so valid source URLs are preserved without fabricated YouTube links.
- Fixed quality caps for MKV and WebM so fallback selectors can no longer silently exceed the requested resolution.
- Split fast local runtime health checks from GitHub update checks, bounded network and tool probes, and made runtime installs checksum-verified, same-volume, atomic, and rollback-safe.
- Hardened app updates by requiring the exact release checksum manifest and verifying the NSIS installer SHA-256 before launch; stale partial installers are cleaned automatically.
- Blocked runtime and app updates while inspections, queued starts, downloads, or conversions are active, and registered progress listeners before startup checks so early events are not lost.
- Updated bundled extraction tools to `yt-dlp 2026.07.04` and Deno `2.9.2`, added a self-contained portable ZIP and reproducible runtime packager, upgraded supported frontend dependencies, and added Rust and Vitest regression coverage for the new reliability paths.

## v0.5.2 - 2026-06-23

- Added a managed downloader runtime layer so release builds resolve `yt-dlp`, FFmpeg, FFprobe, and Deno deterministically from app-controlled locations instead of silently depending on user machine state.
- Updated the bundled YouTube runtime path to `yt-dlp 2026.06.09` with Deno-backed JavaScript extraction support, deterministic `yt-dlp` config flags, and clearer YouTube failure diagnostics.
- Fixed the runtime health check so FFmpeg and FFprobe are probed with their supported `-version` flag, preventing false `Runtime missing` states after install.
- Tightened MP4 format selection to prefer MP4-compatible streams and added copyable diagnostics for downloader/runtime failures.

## v0.5.0 - 2026-04-18

- Added a Windows auto-update flow that checks the latest stable GitHub Release from inside the app, downloads the published NSIS installer, and relaunches automatically after install.
- Hardened the updater path with SemVer tag normalization, strict NSIS asset matching, HTTPS installer URL validation, temp `.part` downloads, duplicate-install guards, and truncated-download detection before installer handoff.
- Improved misleading failure handling by stripping non-actionable DRM warning lines out of the surfaced download error when a real extractor or ffmpeg failure is also present.

## v0.4.2 - 2026-04-17

- Smoothed the visible download percent and ETA display so both now refresh at a steadier 500 ms cadence instead of snapping multiple times per second.
- Kept the displayed download percent monotonic during active downloads so progress no longer jumps backward mid-transfer when `yt-dlp` emits noisy per-stage updates.
- Preserved the underlying download, scheduler, and cancellation behavior by keeping the fix entirely in the renderer display layer.

## v0.4.1 - 2026-04-11

- Improved large playlist loading by enabling lazy `yt-dlp` playlist enumeration and switching the backend parser to typed streaming deserialization.
- Removed the worst UI freeze when adding large playlist selections by batching queue-row insertion across animation frames instead of appending everything in one blocking update.
- Preserved the existing playlist picker flow, queue behavior, auth handling, and 5-active-download scheduler while making big imports materially faster and more responsive.

## v0.4.0 - 2026-04-11

- Fixed queue-wide cancellation so `Cancel All` now stops active work, clears queued starts, and prevents the scheduler from immediately restarting new downloads mid-cancel.
- Changed pending downloads to use the current cookie settings at the moment they start, which makes auth-required downloads more reliable after switching browsers or updating `cookies.txt`.
- Added in-place retry for failed and cancelled rows, along with clearer auth-specific error messages for X/Twitter guest-token failures and stale or locked cookie sources.
- Reused already-fetched playlist metadata when adding batches to the queue instead of re-querying every selected entry, reducing extractor churn and auth-related failure surface.
- Tightened `cookies.txt` validation so missing files fail early with a clear error before `yt-dlp` is spawned.

## v0.3.5 - 2026-04-08

- Fixed X and Twitter downloads that were failing with `Failed to query API` and `Bad guest token` errors by retrying through a safer `yt-dlp` fallback path.
- Reworked the queue scheduler to cap bulk downloads at 5 active items, keep queued rows editable, and reliably advance the next item after completion, cancellation, or errors.
- Hardened the desktop app with a real Tauri CSP, stricter backend request validation, `https`-only thumbnails, and removal of the unused opener capability.
- Reduced backend memory use by streaming playlist parsing, bounding stored stderr output, and hoisting progress regex compilation.

## v0.3 - 2026-04-08

- Replaced the app, taskbar, window, shortcut, and installer icon set with the new Nuclear artwork and rebuilt the Windows release as `0.3.0`.
- Switched the repository license and package metadata to the custom all-rights-reserved source-available terms.
- Updated the README and release-facing docs to clarify that Windows binaries are distributed through GitHub Releases, not stored in the source repo.
- Added the support link to the README and cleaned up the public release/distribution messaging.
