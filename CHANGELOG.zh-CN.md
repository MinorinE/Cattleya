# 更新日志

**Floatune** 的所有重要变更都记录在这里。

格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循
[语义化版本](https://semver.org/lang/zh-CN/)。

[English](CHANGELOG.md)

---

## [未发布]

### 变更
- 设置窗改为全自绘 Direct2D 分层窗口，开合采用弹簧驱动的「原位破茧」过渡，替换掉原生 Win32 控件对话框。
  主卡与设置窗共用同一渲染器，两者同时打开时的峰值内存下降。

### 修复
- 高分屏或任务栏自动隐藏配置下，`island` 灵动岛不会再滑到任务栏下方被遮挡。

---

## [1.1.0] — 2026-12-09

功能升级期（M6–M9）。每个里程碑收尾后都重新复核了内存与 CPU 预算。

### 新增
- **M6 · 无彩暗黑画册风主卡重设计。** 整卡无彩色，封面是唯一的色彩来源，歌名旁一枚 4 px 状态微光点。
  2 px 进度条、临界阻尼弹簧动效，以及一个「只有东西真的在动时才存在」的 30 fps 渲染引擎。
- **M7 · 真实音频频谱。** WASAPI 全局回环采集 + 50 % 重叠 Hann 窗 + 纯 `std` 手写 1024 点基 2 FFT，
  12 频段自适应 AGC，经 Direct2D 软件光栅绘制。播放停止后采集线程挂起。
- **M8 · 任务栏灵动岛、吸边 Mini 与切歌 Peek。** 一块固定透明画布在 `floating` / `island` /
  `mini_left` / `mini_right` 四态间内部变形，切歌时自动短暂展开；帧调度按显示器刷新率自适应
  （稳态 60 fps，165 Hz 原生补间）。
- **M9 · 原生设置页。** 68 个控件、`ChooseColorW` 选色器、四档 `fps_mode` 调度，以及
  `WM_APP_RELOAD_CONFIG` 热重载并保留 INI 注释。现已被上文的 Direct2D 重写版本取代。

### 变更
- 发布打包切换为 `opt-level = "s"` + 全量 LTO + `strip` + 静态链接 CRT。

### 作者机器实测（150 % 缩放 / 165 Hz）
- 常驻内存：播放时 7.85–10.05 MB；`GDI 14 / USER 18–20`。
- 空闲 CPU：暂停播放且补间收敛后，2.50 s 采样窗口内 `0.00 ms`（= `0.000 %`）。
- 发布体积：574.0 KB（587,776 B），单文件，无外部运行时依赖。

---

## [0.1.0] — 2026-12-09

最初的里程碑链（M1–M5）：从空壳一路做到可发布的单文件小组件。

### 新增
- **M1 · 流水线与日志基建。** 不可见窗口、`debug.log` 全生命周期记录、Per-Monitor-V2 DPI 感知，
  `0 %` 空闲 CPU 基线（270 KB，常驻 1.2 MB）。
- **M2 · SMTC 探针。** 多会话枚举择优、曲目元数据、经 WinRT 捕获封面流，事件令牌干净解绑（415 KB）。
- **M3 · 分层卡片渲染。** Direct2D/DirectWrite 文字、WIC 封面解码并预缩至 ≤ 256 px、
  `config.ini` 生成与解析（479.5 KB）。
- **M4 · 交互。** 原生平滑拖拽并记忆位置、异步切歌按钮、自绘托盘图标与中文菜单（529 KB）。
- **M5 · 内存审计与发布打包。** 全仓清掉裸 `unwrap`、WinRT 流即时归还、LTO + strip 静态 CRT 单文件
  （446 KB）。

---

[未发布]: https://github.com/MinorinE/Floatune/compare/v1.1.0...HEAD
[1.1.0]: https://github.com/MinorinE/Floatune/releases/tag/v1.1.0
[0.1.0]: https://github.com/MinorinE/Floatune/releases/tag/v0.1.0
