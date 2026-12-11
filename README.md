# Cattleya v0.2.0

Cattleya 是 Windows 10 / 11（x64）上的桌面音乐卡片。播放器接入 Windows 系统媒体控制（SMTC）后，卡片就能显示歌名、艺人、封面和进度。可以直接切歌、暂停或继续播放；各个按钮能否使用，取决于播放器开放了哪些控制。12 段频谱来自系统输出音频（WASAPI 回环采集）。

## 开始使用

1. 在 [v0.2.0 发布页](https://github.com/MinorinE/Cattleya/releases/tag/v0.2.0) 下载 `cattleya-v0.2.0-windows-x86_64.zip`，解压到可写的文件夹，运行 `cattleya.exe`。无需另装运行时。
2. 打开兼容的播放器，播放一首歌。拖动卡片空白处可以移动位置；启用吸边后，把卡片拖到屏幕左侧或右侧即可进入 Mini 模式。
3. 从系统托盘打开设置。基础模式提供常用选项，高级模式显示更多细节。修改外观时，直接看桌面上的主卡：它就是 **1:1 实时预览**。应用后保存到程序旁的 `config.ini`；取消只撤销尚未应用的改动。

## 封面与 Mini

| 设置 | 可选效果 |
| --- | --- |
| 切歌时的封面过渡（`cover_transition`） | `lens` 缩放淡入、`push` 平移推入、`swap` 旋转交换、`shutter` 快门揭开 |
| 吸边 Mini 的形状（`mini_style`） | `capsule` 胶囊、`tab` 页签、`half_disc` 半圆唱片、`vinyl` 黑胶唱片 |

Mini 会朝屏幕内侧展开。把指针移入或移出时，即使上一次展开或收起还没结束，动画也能从当前位置反向，不必等它播完。启用切歌预览后，新曲目开始时卡片会短暂展开。

想让封面和文字直接浮在桌面上，在深色设置面板把背景不透明度调到零，或在配置文件中设置 `bg_alpha=0`。当 `bg_alpha == 0` 时，卡片不画底板和边框；这不会自动开启鼠标穿透。需要穿透时，可从托盘菜单单独切换。

## 架构与帧率

应用用纯 Rust 编写，唯一的直接依赖是微软的 [windows-rs](https://github.com/microsoft/windows-rs)（`windows` crate）。媒体会话、音频采集和文字绘制使用 Windows 系统接口；单文件发行版不需要独立的 UI 框架或额外第三方运行时。

主卡与设置面板共用按需调度的计时器。播放暂停、界面静止且没有待播动画时，不再安排连续绘制帧，目标是让任务管理器中的空闲 CPU 占用接近 **0%**。在支持高精度计时的系统和 **165 Hz** 显示模式下，原生帧率模式或自适应模式下的高速动画可按约 **6.06 ms** 的间隔请求一帧。这是调度目标，不是实测帧率或 CPU 占用保证。

更多本版变化见 [CHANGELOG](CHANGELOG.md)。

## 许可与致谢

项目许可证见 [LICENSE（GNU GPL v3）](LICENSE)。

- [windows-rs](https://github.com/microsoft/windows-rs)：提供 Rust 调用 Windows API 所用的绑定。
- **Inter** 和 **IBM Plex Sans**：程序内嵌两个字族的 Regular、SemiBold 字重，均使用 SIL Open Font License 1.1。见 [Inter 版权与许可](assets/fonts/Inter-OFL.txt) 和 [IBM Plex Sans 版权与许可](assets/fonts/IBMPlexSans-OFL.txt)。
