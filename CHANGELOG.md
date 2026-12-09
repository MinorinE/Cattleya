# Changelog

All notable changes to **Floatune** are documented here.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project aims to follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

[简体中文](CHANGELOG.zh-CN.md)

---

## [Unreleased]

### Changed
- The settings window is now a fully self-drawn Direct2D layered UI with a spring-driven "in-place unfold"
  transition, replacing the native Win32 control dialog. The card and the settings window now share one
  renderer, which trims peak memory while both are open.

### Fixed
- `island` mode no longer slides underneath the taskbar on high-DPI or auto-hide configurations.

---

## [1.1.0] — 2026-12-09

Feature upgrade sprint (M6–M9). Resident memory and CPU budgets were re-verified after every milestone.

### Added
- **M6 — Achromatic album-sleeve redesign.** The card is fully monochrome; album art is the only source of
  colour, plus a 4 px status dot next to the title. 2 px progress bar, critically damped spring animation,
  and a 30 fps engine that only exists while something is actually moving.
- **M7 — Real-time audio spectrum.** WASAPI loopback capture, 50 % overlap Hann window, hand-written
  1024-point radix-2 FFT in pure `std`, 12 bands with adaptive AGC, drawn through the Direct2D software
  rasterizer. Capture thread suspends when playback stops.
- **M8 — Taskbar island, edge-snap Mini and Peek.** One fixed transparent canvas morphs between
  `floating`, `island`, `mini_left` and `mini_right`; the card expands briefly on track change.
  Adaptive frame pacing derived from the monitor refresh rate (60 fps steady, 165 Hz native tweens).
- **M9 — Native settings page.** 68 controls, `ChooseColorW` picker, four-step `fps_mode` scheduler and
  `WM_APP_RELOAD_CONFIG` hot reload with INI comments preserved. Superseded by the Direct2D rewrite above.

### Changed
- Release packaging switched to `opt-level = "s"` + full LTO + `strip` + statically linked CRT.

### Measured on the author's machine (150 % DPI, 165 Hz)
- Resident memory: 7.85–10.05 MB while playing; `GDI 14 / USER 18–20`.
- Idle CPU: `0.00 ms` over a 2.50 s window (= `0.000 %`) once playback pauses and tweens settle.
- Release binary: 574.0 KB (587,776 B), single file, no external runtime dependency.

---

## [0.1.0] — 2026-12-09

Initial public milestone chain (M1–M5): from an empty shell to a shippable single-file widget.

### Added
- **M1 — Pipeline and logging.** Invisible window, `debug.log` lifecycle, Per-Monitor-V2 DPI awareness,
  `0 %` idle CPU baseline (270 KB, 1.2 MB resident).
- **M2 — SMTC probe.** Session enumeration with best-source selection, track metadata, album-art stream
  capture via WinRT, clean event-token teardown (415 KB).
- **M3 — Layered card renderer.** Direct2D/DirectWrite text, WIC album-art decoding downscaled to ≤ 256 px,
  generated and parsed `config.ini` (479.5 KB).
- **M4 — Interaction.** Native smooth dragging with remembered position, asynchronous transport buttons,
  self-drawn tray icon and menu (529 KB).
- **M5 — Memory audit and release packaging.** No bare `unwrap` left in the workspace, WinRT streams
  released immediately, LTO + strip static-CRT single-file build (446 KB).

---

[Unreleased]: https://github.com/MinorinE/Floatune/compare/v1.1.0...HEAD
[1.1.0]: https://github.com/MinorinE/Floatune/releases/tag/v1.1.0
[0.1.0]: https://github.com/MinorinE/Floatune/releases/tag/v0.1.0
