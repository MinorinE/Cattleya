# Changelog

Notable changes to Cattleya, starting with the first public release.
[简体中文](CHANGELOG.zh-CN.md)

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Release dates are in UTC.

## [Unreleased]

### Changed

- Renamed the project to Cattleya (formerly Floatune). The executable is now `cattleya.exe`; `config.ini` and `debug.log` still live alongside it.

### Added

- Added a playback-order button to the expanded horizontal card. It cycles through the modes supported by the active Windows media session. In testing, NetEase Cloud Music exposed neither repeat nor shuffle state or controls, so the button appeared disabled.
- Added a heart icon to the expanded horizontal card. The tested NetEase Cloud Music session exposed no way to read or change the like state through SMTC, so the heart appeared as a disabled outline.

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

[Unreleased]: https://github.com/MinorinE/Cattleya/compare/v0.1.0...HEAD
[v0.1.0]: https://github.com/MinorinE/Cattleya/releases/tag/v0.1.0
