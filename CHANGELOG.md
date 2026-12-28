# Changelog

Notable changes to Cattleya, starting with the first public release.
[简体中文](CHANGELOG.zh-CN.md)

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Release dates are in UTC.

## [Unreleased]

- Added a first-run guide for the desktop card and tray settings, styled to match the settings window. Existing installations are not interrupted.
- Grouped settings into nine pages with a scrollable content area and fixed action bar, and reduced repeated layout and background drawing when scrolling at high DPI.

## [v0.4.2] - 2026-12-27

- Added mail verification code extraction from configured email sources.
- Added an opt-in `Win+V` clipboard popup near the pointer that restores focus before pasting and samples the clipboard sequence after closing to avoid false copy failures.
- Added an optional in-memory Shelf with copy-only OLE drag and drop, off-thread file preview resolution, and preservation of pre-Shelf layouts when loading legacy settings.
- Added an animated volume overlay for `Shift` + wheel adjustments in folded and expanded views while blocking underlying card actions.
- Hardened configuration reload and startup behavior: explicit reloads validate the full file before replacing live state (preserving current settings and memory on missing, empty, or invalid files), hotkey registrations are staged before replacing working bindings, and autostart registry updates restore the previous value if saving fails.
- Improved lyrics, quota, dock, and rendering reliability: Windows automatic proxy support for lyrics and updater (`WinHTTP` handle unification), metadata identity and worker backoff fixes, independent quota refresh publishing, DPI-aware dock restoration and taskbar island opening direction, stale media discarding in SMTC, and Clippy/draw-pass refactoring.

## [v0.4.1] - 2026-12-14

- Added three card surface materials (`Flat`, `Glass` with specular top rim, and `Luminous` diagonal sheen), decoupled background opacity from foreground text and icons, and introduced the `Taskbar` theme that follows Windows taskbar light/dark and accent colors in real time.
- Replaced the default app icon with the transparent Cattleya orchid icon across the EXE resource, tray icon, window icon, and no-cover placeholder.
- Upgraded Quota and Notifications visuals: provider accent marks, remaining-quota semantic bar colors, status pills, real Windows app icons (cached with bounded memory and initials fallback), three-tier notification typography, hover activation hints, and L1 side accent bar.
- Added four zero-dependency spectrum styles (`Bars`, `Mirror`, `Dots`, `Curve`) and optional lyrics and spectrum toggles for the folded `Strip` mode with background-integrated progress.
- Added smooth position, size, corner-radius, and cross-fade transitions when switching dock modes or card styles, aligned newly entered `Strip` mode with the current island anchor, trimmed Mini borders, and streamlined Mini-to-Portrait morph rendering.
- Added configurable global hotkeys (toggle card, play/pause, open To-Do or Clipboard), hover quick controls (middle-click play/pause and `Shift` + wheel system volume), and bounded `CF_DIB` clipboard image capture with rounded thumbnail previews and standard bottom-up `CF_DIB` writeback.
- Fixed the DeepSeek quota endpoint to honor Windows system proxy settings (`WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`) while keeping local Antigravity loopback direct, relaxed remote timeouts, and separated manual refresh cooldown from automatic tab-entry cooldown.

## [v0.4.0] - 2026-12-14

- All modules now share a `CardManifest` for the displayed frame. Drawing, hit testing and scrolling use the same geometry. A single declaration supplies INI and settings metadata, removing duplicate code.
- L1 pins the notification under the pointer during a click and rechecks its identity on release. Click to activate a verified source window or view the reminder. Back restores the previous card without triggering its actions.
- The wheel switches cards anywhere in L2. Only L3 lists have scrollbars. Leaving the to-do editor saves text or closes an empty draft. Optionally return to Music after folding. Track changes show a music-only Peek without tabs.
- Check Codex and Claude Code subscription usage (5-hour and weekly windows), both local Antigravity pools over loopback and the official DeepSeek API balance. Each source cools down independently, including after Claude HTTP 429 responses. Hovering and wheeling past never query quotas. Stale request generations are discarded.
- With a NetEase track ID, lyrics prefer AMLL TTML DB, then try NetEase YRC or line lyrics. LRCLIB remains the fallback. Choose line or word highlighting. Long lines scroll with playback and fade at clipped edges, reusing cached `TextLayout` objects and the 30 FPS / 1 px throttle.
- SMTC rebinds sessions from the same app by identity and throttles timeline-only updates. Opt-in diagnostics omit media metadata, release the snapshot lock before logging and allow startup if the log is unwritable. `Esc` no longer exits Cattleya.

## [v0.3.1] - 2026-12-13

### Added

- The tray menu can check for a newer stable release. Updating requires a separate confirmation; the app does not check on startup. It downloads the portable EXE over HTTPS, verifies its SHA-256, and replaces it in place. The normal settings location stays unchanged.
- GitHub Releases include a standalone Windows x64 EXE and `SHA256SUMS.txt` alongside the existing ZIP.

### Changed

- Card transitions start immediately when collapsing from Mini. Reversing a transition preserves its current velocity; the quick card and detail view can transition at the same time. Docking follows the changing card geometry.

## [v0.3.0] - 2026-12-13

### Added

- One window now moves between a folded island, Mini or strip (L1), a quick card (L2) and a detail view (L3). Click empty space to toggle detail. Click a tab or use the wheel to switch enabled modules; over a detail list, the wheel scrolls rows instead.
- Opt-in to-dos with native IME input, in-memory text clipboard history with pinning, and separate Chinese/Japanese font selection with a visible fallback warning.
- Optional synced lyrics in the island and music detail view. LRCLIB receives the title, artist and duration on a cache miss. The detail view distinguishes missing timing, no match and lookup failure.
- On-demand quota views and a settings editor for Codex, Claude, DeepSeek, Antigravity and custom endpoints. Local import is explicit and limited to supported settings and developer keys. Keys are protected with Windows DPAPI. A compatible, authorized quota endpoint is required.
- Taskbar flash alerts and same-user, same-session `--notify` messages. A separate experiment reads new Toasts from the current user’s Windows notification database. Both switches and message details default to off. The last 30 alerts stay in memory only.

### Changed

- Seek on supported players. SMTC still selects the player. For NetEase Cloud Music, a read-only local log fallback is on by default for missing playback timing. The heart can send a configurable shortcut. An optional, process-checked loopback CDP connection can provide seek and like-state control on compatible clients; port `0` disables it.
- Closing a module releases its in-memory state and old drawing buffers. Disabling clipboard history also clears pinned entries; saved to-dos and cached lyric files remain on disk.

### Fixed

- Dragging a folded card no longer forces Mini. Taskbar and top islands stay on their horizontal track when expanded. Mini previews are positioned clear of settings.
- The experimental Toast reader handles mixed-case types and sorts by arrival time. When enabled, it also checks database, WAL and SHM headers about every 1.5 seconds to catch writes missed by directory events. It does not replay existing history or query an unchanged, settled database on every tick.

## [v0.2.1] - 2026-12-12

- Added optional startup at sign-in and moved settings to `%APPDATA%\Cattleya\config.ini`. When no user config exists, the previous file next to the executable is copied, not deleted.
- Improved live settings previews and docked rendering.

## [v0.2.0] - 2026-12-11

### Added

- Choose one of four album-art transitions on track changes: `lens`, `push`, `swap`, or `shutter`. The track text fades as the cover changes.
- Choose a left- or right-edge Mini shape: `capsule`, `tab`, `half_disc`, or `vinyl`. Hover to expand, or enable a brief peek when a new track starts.
- Set `bg_alpha=0` for a transparent, frameless card. Mouse click-through remains a separate setting. Inter and IBM Plex Sans are bundled in Regular and SemiBold weights.

### Interaction and appearance

- Mini can reverse direction partway through expanding or collapsing. Its handoff to the full card keeps the current animation position on either edge.
- The dark settings panel has Basic and Advanced modes. Changes preview at actual size on the desktop card itself. Apply sets a new saved baseline; Cancel restores that baseline and discards only later edits.
- The expanded horizontal card includes a playback-order button and a heart indicator. Repeat and shuffle depend on the controls exposed by the player. The tested NetEase Cloud Music session exposed neither those controls nor a like state, so both controls were inactive.

### Architecture and performance

- Renamed Floatune to Cattleya. The single executable is now `cattleya.exe`; `config.ini` and `debug.log` remain alongside it. The official Windows bindings are the only direct crate dependency.
- Separated desktop integration, input and frame scheduling, and split settings state from rendering and input. The renderer reuses cached drawing data and reads shared media snapshots instead of copying them per frame.
- The card and settings share a demand-driven timer. Idle scenes stop requesting frames; active animations can use the display refresh interval, including a 165 Hz target when supported. The scheduler falls back when Windows cannot provide a high-resolution timer.

## [v0.1.0] - 2026-12-09

First public release of the Floatune music widget for Windows 10 and 11 (x64).

### Added

- Shows the current track, artist, album art, and playback progress from compatible Windows media sessions. Control playback without switching to the player, or set a preferred player when several are open.
- Drag the floating card to move it; Floatune remembers its position. You can also dock it by the taskbar or snap it to either screen edge in Mini mode. In a compact mode, hover or change tracks to briefly expand the card.
- Shows a 12-band spectrum from system audio. Audio capture pauses when playback stops, and adaptive frame pacing stops requesting frames when playback and animations are idle.
- Open the redesigned settings window from the tray to preview and adjust the card’s appearance, docking, and playback behavior. Settings are stored in `config.ini`, and the tray menu also provides a mouse click-through toggle.
- Ships as a single executable that doesn’t require a separate Visual C++ runtime installation.

### Performance

- The card and settings window share a CPU renderer, replacing Direct2D/WARP. Text still uses DirectWrite; background gradients use a faster rendering path.

### Fixed

- Keeps the taskbar island visible on high-DPI displays and with taskbar auto-hide enabled.
- Prevents a click-expanded card from staying open when the pointer is already outside it.
- Removes a visible center seam in round shapes caused by blending the center column twice.

[Unreleased]: https://github.com/MinorinE/Cattleya/compare/v0.4.0...HEAD
[v0.4.0]: https://github.com/MinorinE/Cattleya/releases/tag/v0.4.0
[v0.3.1]: https://github.com/MinorinE/Cattleya/releases/tag/v0.3.1
[v0.3.0]: https://github.com/MinorinE/Cattleya/releases/tag/v0.3.0
[v0.2.1]: https://github.com/MinorinE/Cattleya/releases/tag/v0.2.1
[v0.2.0]: https://github.com/MinorinE/Cattleya/releases/tag/v0.2.0
[v0.1.0]: https://github.com/MinorinE/Cattleya/releases/tag/v0.1.0
