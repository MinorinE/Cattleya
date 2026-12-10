# SPEC.md — Floatune v2.0（Windows 通用轻量悬浮音乐卡）

> **致所有参与开发的 AI Agent（架构师 / 审查员 / 编码员）：**
> 本文件是项目的唯一权威技术规范。任何代码修改、文件拆分、依赖变更都必须严格遵守本文件约束。未经人类开发者明确批准，严禁突破本文件的“硬性禁区”。

---

## 1. 项目目标与运行指标

开发一个极简、常驻后台的 Windows 10/11 **全播放器 / 全媒体格式通用桌面悬浮音乐小组件**（**`Floatune`**），采用 **高定暗黑画册风** 视觉体系（全卡无彩色石墨底板，左侧专辑封面为唯一色彩源），支持实时 WASAPI 音频频谱、任务栏左下角「灵动岛」停靠、屏幕边缘「吸边 Mini」折叠、切歌自动短暂展开（Peek）以及原生 Win32 可视化参数设置页。

- **目标平台**：Windows 10 (19041+) / Windows 11，x86_64
- **编译环境**：仅通过 GitHub Actions (`windows-latest`, MSVC, `+crt-static`) 云端构建，人类开发者本地无 Rust 编译环境
- **运行时指标红线**：
  - 常驻内存（RAM）：目标 **5–15 MB**（v0.1.0 实测基线 **1.2–3.5 MB**）
  - 空闲状态（暂停播放、无媒体、且无进行中的过渡补间动画）：**CPU 占用 0%**（必须立即 `KillTimer` 并挂起后台音频采集线程）
  - 最终产物：无外部运行时依赖的单文件 `floatune.exe`（目标 **1–3 MB**）

---

## 2. 技术栈与硬性禁区

### 2.1 锁定技术栈
- **语言**：Rust（Edition `2021`）
- **核心依赖（唯一允许的第三方 Crate）**：
  - 必须严格锁死版本：`windows = "=0.58.0"`（**禁止升级或降级**，禁止引入任何音频、FFT、GUI、图片或配置序列化第三方 Crate）
- **核心系统组件**：
  - 媒体读取与控制：Windows Runtime SMTC（`GlobalSystemMediaTransportControlsSessionManager`，含曲目元数据、播放状态与时间轴 `TimelineProperties`）
  - 全局音频频谱：Windows Core Audio WASAPI Loopback（`IMMDeviceEnumerator` + `IAudioClient` + `IAudioCaptureClient`）+ 纯 Rust 标准库手写 1024 点 Cooley-Tukey Radix-2 FFT
  - 窗口与透明合成：原生 Win32 `WS_POPUP` + `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED` + `UpdateLayeredWindow`（固定最大透明画布 + 内部子矩形形态变形，透明像素天然鼠标穿透）
  - 图形与文字渲染：纯 Rust 零依赖 CPU SDF 抗锯齿光栅器（圆角矩形/描边/椭圆/线性渐变/双线性封面）+ DirectWrite（`IDWriteFactory2::CreateGlyphRunAnalysis`，`DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE` 灰度字形蒙版缓存），零 Direct2D / D3D11 / DXGI / WARP 加载
  - 封面全格式解码：Windows Imaging Component（WIC，`CreateDecoderFromStream` + `IWICBitmapScaler` 预缩放至 `<= 256 px` + `CopyPixels` 拷贝后即时释放 WIC 实例）
  - 播放控制图标：系统内置符号字体（Win11 `Segoe Fluent Icons`，回退 `Segoe MDL2 Assets`）
  - 可视化参数设置页：与主卡同源的 CPU SDF 光栅器 + DirectWrite + `UpdateLayeredWindow` 全自绘暗黑画册风设置窗口（内置临界阻尼弹簧过渡动画，文本输入复用系统 IME/剪贴板能力，内置 HSV 自绘拾色浮层）
- **已核验的 `windows = "=0.58.0"` Features 完整白名单（共 24 项）**：
  ```toml
  features = [
      "Foundation",
      "Foundation_Collections",
      "Foundation_Numerics",
      "Media_Control",
      "Storage_Streams",
      "Win32_Foundation",
      "Win32_System_Com",
      "Win32_System_LibraryLoader",
      "Win32_System_Threading",
      "Win32_Media_Audio",
      "Win32_Media_KernelStreaming",
      "Win32_Media_Multimedia",
      "Win32_UI_Controls",
      "Win32_UI_Controls_Dialogs",
      "Win32_UI_Input_KeyboardAndMouse",
      "Win32_UI_WindowsAndMessaging",
      "Win32_UI_HiDpi",
      "Win32_UI_Shell",
      "Win32_Graphics_Dxgi_Common",
      "Win32_Graphics_Gdi",
      "Win32_Graphics_Direct2D",
      "Win32_Graphics_Direct2D_Common",
      "Win32_Graphics_DirectWrite",
      "Win32_Graphics_Imaging",
  ]
  ```

### 2.2 硬性禁区（严禁违反）
1. **禁止引入异步运行时与第三方库**：严禁添加 `tokio`、`cpal`、`rustfft`、`egui`、`tauri`、`winit`、`image`、`serde` 等任何外部 Crate。
2. **严格受控的按需自适应高帧率调度纪律（变形跟随屏幕高刷 / 稳态 60 FPS / 空闲 0% CPU）**：
   - 采用 Win10 原生高精度等待定时器 `CreateWaitableTimerExW(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)` + `MsgWaitForMultipleObjects`（模态拖拽/菜单期间允许临时辅以 `15 ms` 单一 `SetTimer` 兜底，退出模态立即销毁），通过 `EnumDisplaySettingsW` 自动读取当前所在显示器刷新率（如 `165 Hz`，夹紧于 `60..=360 Hz`）。
   - **四档可配置按需帧率（`fps_mode`: `adaptive` | `native` | `60` | `30`，默认 `adaptive`）**：① 默认 `adaptive`（自适应高刷）在存在进行中的交互/形态/换轨/微光点补间动画或悬停/Peek 倒计时时，按**当前显示器原生刷新率（如 `165 FPS`）**丝滑推进，无补间过渡仅处于 `Playing` 稳态推进频谱或连续进度条时自动降档至 **`60 FPS`**；`native` 档在动画与稳态播放期均跟随显示器原生刷新率；`60` / `30` 档在活跃期分别锁定 `60 FPS` / `30 FPS`；② 无论处于哪一档，一旦播放暂停/停止/无媒体 **且** 所有补间动画全部收敛，必须 **立即 `CancelWaitableTimer` 停表并退回阻塞 `GetMessageW`**，确保空闲 CPU 严格归零（`0%`）。
   - 帧回调内 **严禁** 轮询 SMTC 接口拉取歌曲信息，**严禁** 调用 `timeBeginPeriod` 修改全局系统时钟中断频率，严禁另起后台 `sleep` 渲染循环。
3. **禁止使用 `SetParent` 注入任务栏**：任务栏「灵动岛」模式必须保持独立置顶分层窗口身份，通过 `FindWindowW(w!("Shell_TrayWnd"), None)` 读取任务栏矩形坐标覆盖停靠；**严禁调用 `SetParent` 将窗口嵌入 `explorer.exe`**，避免展开时被任务栏窗口边界裁剪或引发 Explorer 崩溃。
4. **禁止在动画期间频繁 `SetWindowPos` 改窗口尺寸或重建 DIB**：三种形态（完整卡片 / 灵动岛胶囊 / 吸边 Mini 贴片）切换动画必须采用 **“固定最大透明画布（默认逻辑 `336 × 96`）+ Direct2D 内部子区域变形重绘”** 方案，利用 `UpdateLayeredWindow` 对 `Alpha = 0` 像素原生鼠标穿透的特性，彻底杜绝闪烁与 GDI 句柄抖动。
5. **设置页全自绘视觉与资源回收红线（v1.2 修订，经人类开发者批准放开原“禁 Direct2D 手绘设置页”约束）**：`src/settings.rs` 采用与主卡同源的 `D2D1_RENDER_TARGET_TYPE_SOFTWARE` + `UpdateLayeredWindow` 全自绘 高定暗黑画册风设置窗口，内置临界阻尼弹簧过渡动画（开窗/关窗、悬停、滑块、开关、分页/焦点反馈），严禁引入任何第三方 GUI 框架或拉起硬件 D3D11；文本/数值编辑允许复用系统原生 IME/剪贴板能力（无边框暗色子 `EDIT` 或自绘配合系统输入法），选色支持自绘或调用 `ChooseColorW`；关闭设置窗后必须立即释放全部 D2D/GDI 画布资源并停表，确保常驻内存不爬升、空闲 CPU 严格归零。
6. **禁止读取第三方播放器进程内存或注入 DLL**：仅使用官方 SMTC 与官方共享模式 WASAPI Loopback。

---

## 3. 代码目录与严格六文件边界

整个项目源码仍限制在 **`src/` 下最多 6 个顶层模块**，允许 `src/render/` 按职责拆分为子模块（`mod.rs`、`surface.rs`、`text.rs`、`animation.rs`、`layout.rs` 及后续独立样式文件）。

```text
.
├── .github/workflows/build.yml   # GitHub Actions 云端编译流水线
├── Cargo.toml                    # 锁定 windows = "=0.58.0" 与 24 项白名单特性
├── SPEC.md                       # 本规范文档
├── PROGRESS.md                   # 当前开发阶段、实机现象与验收台账
└── src/
    ├── main.rs                   # 入口、日志与崩溃钩子、按需自适应高刷调度（跟屏高刷/60FPS/空闲0%）、形态/停靠/Peek 状态机、拖拽与托盘
    ├── smtc.rs                   # 独立 MTA 线程、通用 SMTC 会话监听（含时间轴基准）、异步播放控制通道
    ├── render/                   # 暗黑画册风 Direct2D/DirectWrite/WIC 渲染、临界阻尼补间与三态画布内变形绘制
    │   ├── mod.rs
    │   ├── surface.rs
    │   ├── text.rs
    │   ├── animation.rs
    │   └── layout.rs
    ├── config.rs                 # 外部 config.ini 自动生成、容错解析与键值原地持久化
    ├── audio.rs                  # [M7 新增] 独立 WASAPI 全局回环采集线程、1024 点纯 Rust FFT 与 12 频段无锁输出
    └── settings.rs               # [M9 新增 / v1.2 改全自绘] Direct2D 软件光栅 暗黑画册风设置窗口 + 临界阻尼过渡动画与实时热重载
```

### 各模块职责红线
- `src/main.rs`：管理按需自适应高刷调度器（交互补间跟随显示器原生高刷、稳态播放 `60 FPS`、空闲立即停表 `0%` CPU）、形态与停靠位置同步、切歌 Peek 倒计时（鼠标悬停期间暂停倒计时）、按钮命中与原生拖拽、系统托盘及自定义消息 `WM_APP_MEDIA_UPDATE` / `WM_APP_RELOAD_CONFIG`。
- `src/smtc.rs`：除曲目/歌手/封面/播放状态外，通过 `GetTimelineProperties()` 与 `TimelinePropertiesChanged` 记录时间轴快照 `(start_ms, end_ms, position_ms, captured_at)`（退出/换绑时必须一并 `RemoveTimelinePropertiesChanged`）；主线程按 `captured_at` 线性推算实时播放进度比例，不在定时器中跨线程查询 WinRT。
- `src/render/`：
  - 像素格式强制 `DXGI_FORMAT_B8G8R8A8_UNORM` + `D2D1_ALPHA_MODE_PREMULTIPLIED`，文字抗锯齿强制 `D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE`。
  - 严格执行 **v4 · 高定暗黑画册风** 几何与色彩令牌（见第 4 节）：全卡除封面外无彩色，纯色石墨底板（无顶部高光渐变）、1 物理像素 `#FFFFFF × 0.08` 内描边、歌名右侧 `4 px` 状态微光点（含 `8 px` `FillEllipse` 光晕）、`12` 根 `3 px` 频谱柱、`2 px` 连续进度条、静止无底色而悬停显现 `#FFFFFF × 0.06` 圆角块的三枚控制按钮。
  - 所有过渡动效统一采用 **临界阻尼解析弹簧**（$\zeta = 1$，$x(t) = 1 - e^{-\omega t}(1 + \omega t)$，无过冲回弹）。
- `src/audio.rs`（M7 起启用）：SMTC 非 `Playing` 或 `spectrum_enabled=false` 时必须调用 `IAudioClient::Stop()` 并阻塞挂起采集线程（`0%` CPU）；播放时采集系统默认输出回环 PCM/Float 流，Hann 窗 + 手写 1024 点基 2 FFT 映射为 `40 Hz–14 kHz` 对数 12 频段归一化电平 `[0.0..=1.0; 12]`，支持默认声卡热切换自动重连。
- `src/settings.rs`（M9 起启用，v1.2 升级为全自绘）：单实例全自绘 高定暗黑画册风设置窗口，复用 `D2D1_RENDER_TARGET_TYPE_SOFTWARE` + `UpdateLayeredWindow` 与临界阻尼弹簧过渡动画（开窗/关窗、悬停、滑块、开关、焦点反馈），支持编辑全部 26 项 `config.ini` 参数（文本输入复用系统 IME/剪贴板，选色支持自绘或 `ChooseColorW`）；点击“应用”或“保存”写回 `config.ini` 并向主窗口发送 `WM_APP_RELOAD_CONFIG` 立即生效；关闭后立即释放全部 D2D/GDI 画布资源并停表保持空闲 `0%` CPU。

---

## 4. 视觉几何、折叠形态与外部配置规范

### 4.1 v4 · 高定暗黑画册风基准参数（96 DPI 逻辑像素，完整展开态）
- **画布尺寸**：默认 **`336 × 96`**（`PAD = 12`，卡片圆角默认 **`corner_radius = 18`**；物理像素统一 `round(逻辑 * dpi / 96)`）。
- **左侧封面**：`(12, 12) → (84, 84)`（`72 × 72`），同心内圆角 `max(0, corner_radius - 12)`（默认 `6`），外覆 1 物理像素 `#FFFFFF × 0.06` 压边；无封面时填 `#FFFFFF × 0.05` 圆角底 + 居中 `24 px` `\u{E8D6}` 音符（`artist_color × 0.55`）。
- **文字区与 4px 状态微光点**：
  - 横向范围 `x: 98 → 324`（`226 px`），底边向上锚定于 `y = 50`：`artist_h = ceil(artist_size * 1.5)`，`title_h = ceil(title_size * 1.4)`，`artist` 框 `(98, 50 - artist_h, 324, 50)`，`title` 框 `(98, artist_top - title_h - 1, 324, artist_top - 1)`。
  - 有活跃媒体时，歌名最大排版宽度预留 `14 px` 微光点余量；通过 `IDWriteTextLayout::GetMetrics` 测得歌名实际渲染墨迹宽度 `tW` 后，在 `dx = 98 + tW + 10`（距歌名右缘 `8 px` + 半径 `2 px`）、竖直对齐字面中心处用 `FillEllipse` 绘制状态微光点（播放态：`Ø8` 光晕 `accent_color × 0.14` + `Ø4` 核心 `accent_color × 0.95`；暂停态：`Ø4` 核心 `artist_color × 0.45`；临界阻尼 $\omega = 22$ 过渡）。
- **12 柱频谱槽**：`x: 98 → 167`（`12` 根 × 宽 `3 px`，间距 `3 px`），基线 `y = 84`，柱高 `2 → 22 px`，圆角 `1.5`，色值 `accent_color × 0.50`；30 FPS 一阶平滑（上升攻击系数 `0.30`，下落释放系数 `0.10`）；暂停/无媒体时平滑落回 `2 px` 静态圆点（`spectrum_enabled=false` 时隐藏）。
- **2px 连续进度条**：`x: 98 → 324`，`y: 88 → 90`（高 `2 px`，圆角 `1.0`），底槽 `accent_color × 0.10`，已播填充 `accent_color × 0.82`（连续无断口；无媒体或播放器不提供有效时长时平滑隐藏）。
- **三枚控制按钮**：视觉框 `32 × 32`，中心 `cy = 68`（`y: 52 → 84`），`xs = [220, 256, 292]`，圆角 `8`；命中区各 `36 × 36`（`x: 218..254 / 254..290 / 290..326, y: 50..86`）。静止零底色，悬停浮现 `#FFFFFF × 0.06` 圆角块（按下 `0.10` + 缩放 `1.0 → 0.94`）；中间播放/暂停图标 `20 px`（`accent_color × 1.0`），两侧上/下一首图标 `16 px`（`accent_color × 0.62`，悬停提亮至 `≈ 1.0`）。

### 4.2 三种形态与自动展开（M8 固定画布内部变形规范，详见 `design/DESIGN.md` §10）
窗口 `HWND` 与离屏 DIB 恒定保持展开态最大画布（默认逻辑 `336 × 96`），内部按形态插值因子 `morph ∈ [0.0, 1.0]`（`0.0` = 折叠，`1.0` = 完整展开；临界阻尼展开 $\omega = 24$、收回 $\omega = 18$；折叠层在 `morph ∈ [0.00, 0.30]` 淡出，展开层按 `SetTransform` 比例缩放在 `morph ∈ [0.60, 1.00]` 淡入）在锚点处变形绘制子卡片，其余区域清空为全透明（自动鼠标穿透）：
1. **自由悬浮态（`dock_mode=floating`）**：恒为 `morph = 1.0` 完整卡片；拖拽松手时若距当前显示器工作区左右边缘 `<= edge_snap_distance`（默认 `24` 逻辑 px），自动切入对应侧吸边 Mini 态（从边缘往内拖出则恢复 `floating`）。
2. **任务栏左下角灵动岛（`dock_mode=island`）**：读取 `Shell_TrayWnd` 屏幕矩形，将最大画布左下角锚定至 `taskbar.left + island_offset_x`、`taskbar.bottom - island_offset_y`；折叠态（`morph = 0.0`）在画布左下角 `(0, 60) → (176, 96)` 绘制 **`176 × 36`** 紧凑胶囊（R18 胶囊圆角 + `(4, 64)` 处 **`28 × 28` 正圆封面** + `x: 44 → 140` 单行歌名 + 右侧 `(158, 78)` 处 4 柱微缩律动/暂停微光点），触发悬停或切歌 Peek 时向右上平滑放大至 `336 × 96` 完整卡片。
3. **屏幕左右吸边 Mini（`dock_mode=mini_left` / `mini_right`）**：画布紧贴屏幕工作区左缘或右缘；折叠态（`morph = 0.0`）在贴边侧垂直居中 `y: 20 → 76` 绘制 **`56 × 56`** 圆角悬浮贴片（R18 外圆角 + `40 × 40` r10 封面 + 封面右下角内收 `8 px` 带 `Ø10` 石墨底圈的状态微光点），触发悬停或切歌 Peek 时向屏幕内侧平滑展开为 `336 × 96` 完整卡片。
4. **悬停防误触节奏与切歌自动展开（Peek）**：
   - **悬停展开与防抽搐**：鼠标进入当前可见子卡片轴对齐矩形 `card_rect` 停留 **`150 ms`** 后触发展开（折叠态 `morph < 0.90` 时左键点击可跳过 `150 ms` 立即展开，且 `morph < 0.90` 期间禁用播放控制按钮防误触）；鼠标移出 `card_rect` 给予 **`300 ms`** 离开宽限期，超时后平滑收回（倒计时复用主窗口唯一按需 `33 ms` 定时器，静止收敛后立即 `KillTimer` 保持 `0%` CPU）。
   - **切歌 Peek**：处于折叠态（`island` / `mini_left` / `mini_right`）且 `peek_on_track_change=true` 时，曲目 `(app, title, artist)` 变化（启动首帧快照与单纯封面晚到除外）自动展开至 `morph = 1.0`，待展开至 `morph >= 0.95` 后开始扣减 `peek_duration_sec`（默认 `3.5` 秒）；鼠标位于 `card_rect` 内时冻结倒计时（移出后若剩余 `< 0.30s` 补足 `0.30s`），归零后以 $\omega = 18$ 平滑收回 `morph = 0.0`。

### 4.3 `config.ini` v2.0 标准字段
```ini
# 窗口位置、展开画布尺寸与圆角（逻辑像素，按系统 DPI 自动缩放）
x=100
y=100
width=336
height=96
# 整体缩放，范围 0.75–1.60，与显示器 DPI 相乘；任务栏灵动岛实际使用上限 1.25
ui_scale=1.0
# 两种灵动岛的折叠胶囊宽度，范围 176–300 逻辑像素
island_width=176
corner_radius=18

# 外观配色（高定暗黑画册风默认预设：全卡无彩色，封面为唯一色彩源）
bg_color=#141416
bg_alpha=240
title_color=#FFFFFF
artist_color=#8A8A93
accent_color=#F2F2F4

# 字体与字号
font_family=Microsoft YaHei UI
title_size=16
artist_size=12

# 频谱、进度条开关与帧率档位（fps_mode: adaptive | native | 60 | 30）
spectrum_enabled=true
progress_enabled=true
fps_mode=adaptive

# 展开后的主卡样式，适用于所有停靠形态（card_style: horizontal | portrait）
# portrait 使用 192 × 296 逻辑像素，保留横向卡片的 width 和 height 配置
card_style=horizontal

# 停靠形态与切歌自动展开（dock_mode: floating | island | mini_left | mini_right | island_top）
dock_mode=floating
edge_snap_enabled=true
edge_snap_distance=24
island_offset_x=12
island_offset_y=6
peek_on_track_change=true
peek_duration_sec=3.5

# 播放源匹配与鼠标穿透（preferred_app 留空表示通吃任意播放器）
preferred_app=
fallback_any_player=true
click_through=false
# 窗口置顶，与全屏自动隐藏独立生效
always_on_top=true
# 前台应用全屏时隐藏主窗口，暂停绘制与频谱采集；退出全屏后恢复
hide_on_fullscreen=true
```

---

## 5. 渐进式串行里程碑（严禁跳级或合并一步到位）

### v1.0 基础里程碑（✅ M1–M5 已全部实机验收通过并发布 v0.1.0）
- **M1 · 空壳流水线与日志基建**（✅ 已完成）
- **M2 · 无界面 SMTC 探针**（✅ 已完成）
- **M3 · 透明卡片渲染与外置配置**（✅ 已完成）
- **M4 · 交互控制与系统托盘**（✅ 已完成）
- **M5 · 内存审计与 Release 打包**（✅ 已完成 — `446 KB` 单文件静态 CRT）

### v2.0 升级里程碑（严格按 M6 → M7 → M8 → M9 串行推进）
在上一阶段未经人类开发者实机双击验收确认前，**严禁提前编写下一阶段代码**：

- **M6 · 新 UI 视觉适配与按需动画引擎**（✅ 已完成）
  - **允许改动文件**：`Cargo.toml`（一次性锁定 24 项白名单 features 以预热 CI 缓存）、`src/config.rs`、`src/smtc.rs`（补充零轮询 `TimelineProperties` 时间轴基准快照）、`src/render.rs`、`src/main.rs`。**严禁**新建 `audio.rs` 或 `settings.rs`。
  - **核心内容**：全面落地 **v4 · 高定暗黑画册风** `336 × 96` 布局（石墨底板、1px 内描边、`72×72` 同心圆角封面、歌名右侧 `4px` 状态微光点 + 光晕、`2px` 实时插值连续进度条、无底色悬停白块三按钮）、临界阻尼解析弹簧引擎（悬停、按压缩放、换轨封面淡入、微光点明暗）以及主窗口唯一 `33 ms`（30 FPS）按需 `SetTimer` / `KillTimer` 调度器（M6 频谱槽先使用确定性合成伪律动波形验证 30 FPS 渲染与暂停归零机制，不动 WASAPI）。
  - **验收标准**：CI 绿灯出 `floatune.exe`；实机画面与 `design/preview.html` 像素级一致（全卡除封面外无彩色、状态微光点紧随歌名墨迹右侧、进度条平滑推进、按钮悬停/按压阻尼顺滑）；暂停播放且补间收敛后，定时器立即销毁，任务管理器空闲 CPU 严格回到 `0%`。

- **M7 · 真实音频频谱接入**（✅ 已完成）
  - **允许改动文件**：新增 `src/audio.rs`，接入 `src/main.rs` 与 `src/render.rs`。**严禁**提前写 M8 折叠形态或 M9 设置页。
  - **核心内容**：实现独立线程共享模式 WASAPI 全局 Loopback 采集 + 50% 重叠 Hann 窗 + 纯 Rust 手写 1024 点基 2 FFT + 12 频段功率积分与自适应响度包络（AGC），输出 `40 Hz–14 kHz` 对数 12 频段真实电平，并将 Direct2D 切换为 `D2D1_RENDER_TARGET_TYPE_SOFTWARE` 纯 CPU 矢量化光栅；非 `Playing` 或关闭频谱时立即停止 `IAudioClient` 并挂起采集线程，处理静音标志与默认声卡热插拔恢复。
  - **验收标准**：播放任意音乐/视频时 12 根频谱柱随真实鼓点与人声灵敏律动；私有工作集稳定在 `~8 MB` 量级，暂停播放 1 秒内任务管理器 CPU 严格回落至 `0%`，插拔耳机/切换声卡不崩溃不失灵。

- **M8 · 任务栏灵动岛、吸边 Mini 与切歌自动展开**（✅ 已完成）
  - **允许改动文件**：更新 `src/main.rs`、`src/render.rs`、`src/config.rs`。**严禁**提前写 M9 `src/settings.rs`。
  - **核心内容**：基于“固定最大透明画布 + 内部子区域形态变形”方案实现 `Shell_TrayWnd` 左下角覆盖式灵动岛模式、拖拽近边自动吸附 Mini 模式、托盘快速切换停靠形态菜单项、折叠态切歌自动展开（Peek 停留 `peek_duration_sec` 秒 + 鼠标悬停冻结倒计时 + 移出平滑收回）状态机，以及 `165Hz / 60FPS` 自适应高精度帧率调度引擎。
  - **验收标准**：灵动岛准确停靠任务栏左下角且展开时不被裁剪、不闪烁；拖近屏幕左右边缘顺滑吸附折叠为 Mini 贴片；折叠态切歌自动平滑展开并在悬停时保持不收回，透明留白区鼠标点击 100% 穿透到底层窗口，静止时 CPU `0%`。

- **M9 · 原生设置页与全量内存审计**（🔄 当前阶段）
  - **允许改动文件**：新增 `src/settings.rs`，完善 `src/main.rs`、`src/config.rs` 及全仓 6 文件终审。
  - **核心内容**：从托盘/右键菜单打开纯原生 Win32 标准控件设置窗口（含 `ChooseColorW` 原生选色器），点击“应用/保存”写回 `config.ini` 并发送 `WM_APP_RELOAD_CONFIG` 实时热生效；完成全仓 6 文件 COM / WASAPI / GDI / D2D / Win32 控件句柄成对释放与 `0` 裸 `unwrap` 终版审计打包（发布 `v2.0.0`）。
  - **验收标准**：设置页所有滑块/下拉框/复选框/选色器操作直观且点击应用立即热更新主卡片；反复开关设置页、切换形态与连续切歌 20 次后常驻内存稳定在 **5–15 MB** 无爬升，暂停空闲 CPU 严格 `0%`。

---

## 6. 多 Agent 协作纪律

1. **整文件输出原则**：任何修改源码的回复，**必须输出完整、可直接全选覆盖的单个文件内容**，严禁使用 `// ... 其余代码省略` 或局部 diff 片段。
2. **报错闭环原则**：遇到 GitHub Actions 编译报错，仅修改报错直接相关的代码与必要的 `Cargo.toml` feature，严禁顺手重构无关逻辑或擅自跳级。
3. **两振换人原则**：同一编译错误或运行 Bug 经编码 Agent 连续修复 2 次仍未解决时，停止原地修改，将完整源码与完整报错日志移交审查 Agent 做根因分析。
4. **文档同步原则**：每个里程碑实机验收通过后，由审查 Agent 更新 `PROGRESS.md`，明确记录已完成项、实测指标与下一阶段唯一任务。
