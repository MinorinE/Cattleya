# Cattleya

Windows 10 / 11（x64）桌面音乐卡片。平时可以贴在任务栏或屏幕顶部，只留一行歌名或歌词；想换歌、勾掉待办或找回刚复制的文字时，展开同一张卡片即可。

**本文对应 v0.3.1。** 可用版本见 [GitHub Releases](https://github.com/MinorinE/Cattleya/releases)。版本差异见 [中文更新日志](CHANGELOG.zh-CN.md) · [English changelog](CHANGELOG.md)。

## 开始使用

1. 下载对应版本的 Windows x64 压缩包，解压后运行 `cattleya.exe`，无需另装运行时。
2. 在接入 Windows 系统媒体控制（SMTC）的播放器里放一首歌。歌名、艺人、封面、进度和可用按钮取决于播放器提供的信息。12 段频谱取自系统输出音频（WASAPI 回环采集）。
3. 右键单击托盘图标打开「设置」。在「停靠」选择形态，在「交互」开启需要的功能，然后点「应用」。桌面主卡会实时预览外观；预览不会提前启动剪贴板或通知监听。

设置保存在 `%APPDATA%\Cattleya\config.ini`。如果这里还没有配置，程序会尝试从可执行文件旁的旧 `config.ini` 迁移，保留原文件。

### 检查更新

右键打开托盘菜单，点「检查更新」。检测到新版后，确认才会下载、校验并重启。原地更新要求 EXE 所在目录可写；不便写入时，也可从 Releases 手动下载替换。

## 一张卡片，三种展开程度

| 状态 | 怎么用 |
| --- | --- |
| 收起（L1） | 可选任务栏灵动岛、顶部灵动岛、左/右吸边 Mini 或极简条。悬停或单击展开。拖动灵动岛主体可水平调整位置，拖动中不会变成 Mini。 |
| 快捷卡片（L2） | 自由悬浮时直接显示主卡。可切歌、暂停、拖动进度条（需播放器支持），也可在待办页勾选任务、在剪贴板页点按复制。 |
| 详情（L3） | 单击卡片空白处展开完整列表或大封面音乐页；再点空白处或按 `Esc` 返回。按住空白处拖动是移动卡片，不会切换层级。 |

启用扩展后，按「音乐 → 待办 → 剪贴板 → 额度 → 通知」排列，只显示已启用的模块。点顶部标签或在快捷卡片上滚动鼠标滚轮切页。详情页中，滚轮在列表内滚动内容，在顶部标签栏切页。只用音乐时不显示标签栏。

## 可选功能与数据去向

以下功能都在「设置 → 交互」中开启，默认关闭。待办、歌词缓存和额度配置位于 `%APPDATA%\Cattleya\`。

- **待办清单**：在详情页点「添加待办...」，用系统输入法输入，按 `Enter` 保存。可以勾选、删除或清除已完成项。待办保存在 `todos.txt`，关闭模块不会删除文件。
- **剪贴板历史**：只记录开启后新复制的文本。可以复制、置顶、删除或清空非置顶项。默认保留 30 条非置顶记录，可调到 10–100 条。历史只在内存中，关闭模块或退出后连同置顶项一起清空。
- **同步歌词**：开启后，未命中本地缓存的曲目会按歌名、歌手和时长向 LRCLIB 查询同步歌词。匹配结果缓存在 `lyrics\`。灵动岛可显示当前句，音乐详情页可显示下一句和随歌词提供的译文。暂停或没有可用歌词时，灵动岛回到歌名。缺少有效进度、未匹配或请求失败时，可在播放中的音乐详情页查看原因。

### Agent 额度

在「设置 → 交互」启用并应用，再到「额度配置」选择来源，点「保存配置」。所有来源默认关闭。只有主动点额度标签、托盘入口或「刷新」才查询，冷却 5 分钟。悬停、滚轮经过、保存设置不会发起查询。进度条表示**剩余**，详情的重置倒计时按绘制时刻计算，不唤醒后台轮询。

- **Codex**：选择受信任的官方 `codex.exe`。刷新时通过 [App Server](https://developers.openai.com/codex/app-server/) 检查生效的官方配置与 ChatGPT 登录类型，读取用量窗口。配置无法验证、使用非 ChatGPT 登录等情况不会猜测额度。
- **Antigravity**：选择受信任的 `agy.exe`，使用支持 [usage --json](https://antigravity.google/docs/cli/commands/usage/) 的版本及已登录的 Google 订阅。按 Gemini、Claude/GPT 分池，每池显示返回窗口中剩余比例最低的一项及该项重置时间。没有百分比时不按余额猜算。
- **Claude Code**：只读自愿导出的[状态栏额度](https://code.claude.com/docs/en/statusline#rate-limit-usage)，不访问 OAuth、账号文件或网络。没有接入时提示配置快照，超过 24 小时或窗口已过期不显示旧额度。
- **DeepSeek**：仅此项需要填写 API Key，使用固定的[官方余额接口](https://api-docs.deepseek.com/api/get-user-balance)。限流时保留上次余额，按服务端提供的等待秒数或延长冷却期处理，不自动重试。

两个 CLI 必须由你选择本机可信的原生程序；刷新时会启动它们，登录和联网由官方客户端处理。请勿选用下载目录中的未知程序。路径和 DeepSeek 密钥经当前用户的 DPAPI 保护，随开关保存在 `%APPDATA%\Cattleya\quota-v4.dat`。旧版 `quota.ini` 和 `quota_secrets.dat` 不读取、不导入、不删除。

<details>
<summary>Claude Code：手动导出状态栏的两组数字（可选）</summary>

若已有 PowerShell 状态栏脚本，在它解析标准输入 JSON 后加上以下片段（将 `$status` 换成脚本解析所得对象）。无需修改 Cattleya，也不要保存整份状态栏输入。未配置脚本时，先参阅上述官方状态栏文档；应用不会替你安装脚本或修改 Claude 设置。

```powershell
$usage = @{ captured_at = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() }
foreach ($name in 'five_hour', 'seven_day') {
    $window = $status.rate_limits.$name
    if ($null -ne $window.used_percentage -and $null -ne $window.resets_at) {
        $usage[$name] = @{
            used_percentage = [double]$window.used_percentage
            resets_at = [long]$window.resets_at
        }
    }
}
$dir = Join-Path $env:APPDATA Cattleya
[void][IO.Directory]::CreateDirectory($dir)
[IO.File]::WriteAllText((Join-Path $dir 'claude-usage.json'), ($usage | ConvertTo-Json -Compress))
```

只有可用的订阅窗口会出现。停用后如不需要导出，请移除此片段及快照文件。
</details>

### 本机提醒与 Windows 通知

打开「闪烁与本机提醒」并应用，可接收任务栏按钮闪烁和本机命令行提醒。要验证本机通道，保持 Cattleya 运行，在同一用户和登录会话下，从正在运行的程序所在目录打开 PowerShell：

```powershell
.\cattleya.exe --notify "构建完成" "可以查看结果了"
```

在收起的任务栏或顶部灵动岛上，提醒会短暂显示约 3 秒。也可展开「通知」查看最近 30 条。详情默认隐藏，命令行标题仍会显示，请勿放入敏感信息。历史只保存在内存中；清空列表不会清除 Windows 通知中心。

**读取系统通知需另开「读取 Windows 通知库（实验）」并应用。** 该选项默认关闭（`notifications_wpn_db=false`）。等通知页显示「通知库已连接」后，再让应用发送一条新的 Windows Toast：

- 仅读取当前 Windows 用户的 `wpndatabase.db`，启动时不回放旧记录。「显示提醒详情」默认关闭，此时不读取 Toast 正文。
- 目录变化会触发检查。为补上未触发目录事件的写入，开启实验项后还会约每 1.5 秒检查一次数据库及 WAL、SHM 文件头。稳定且没有相关事件时，不会每次都执行 SQL。
- 这是 Windows 内部数据库，系统版本或数据库状态可能影响读取。自绘弹窗若既不写入系统通知库、也不触发任务栏闪烁，就不会自动显示。实验通道不可用时，任务栏和本机通道仍可独立工作。

## 网易云音乐与播放器兼容性

SMTC 决定当前播放源。播放顺序按钮只切换播放器开放的模式；按钮动效只表示收到点击。以下选项位于「高级模式 → 播放源」，仅用于网易云音乐：

- **日志进度**默认开启（`netease_log_progress=true`）。仅在播放中且 SMTC 缺少有效进度时，尝试从本机 `cloudmusic.elog` 增量读取匹配曲目的进度。暂停时停止定时读取。能显示进度不代表一定能拖动跳转。
- **喜欢快捷键**默认为 `Ctrl+Alt+L`，须与播放器的全局快捷键一致，留空禁用快捷键。仅发送快捷键时无法确认真实收藏状态。
- **CDP 端口**默认关闭（`netease_cdp_port=0`）。只在已配置兼容调试接口时填写 1024–65535 的本机端口。Cattleya 检查监听地址是 `127.0.0.1` 且属于 `cloudmusic.exe`，再尝试跳转、读写喜欢状态和补充进度。功能取决于客户端版本；通道不可用时，跳转仍依赖 SMTC，喜欢操作可回退到快捷键。

## 封面与 Mini

| 设置 | 可选效果 |
| --- | --- |
| 切歌时的封面过渡（`cover_transition`） | `lens` 缩放淡入、`push` 平移推入、`swap` 旋转交换、`shutter` 快门揭开 |
| 吸边 Mini 的形状（`mini_style`） | `capsule` 胶囊、`tab` 页签、`half_disc` 半圆唱片、`vinyl` 黑胶唱片 |

Mini 会朝屏幕内侧展开。把指针移入或移出时，即使上一次展开或收起还没结束，动画也能从当前位置反向，不必等它播完。启用切歌预览后，新曲目开始时卡片会短暂展开。

想让封面和文字直接浮在桌面上，在深色设置面板把背景不透明度调到零，或在配置文件中设置 `bg_alpha=0`。当 `bg_alpha == 0` 时，卡片不画底板和边框；这不会自动开启鼠标穿透。需要穿透时，可从托盘菜单单独切换。

在「高级模式 → 文字」中可单独设置「中日文字体」。留空跟随系统；如果指定的字体未安装，设置页会提示回退。英文字母和数字仍使用主字体。

## 架构与资源占用

Cattleya 使用 Rust 编写，唯一的直接依赖是 `windows = "=0.58.0"`。主卡使用 CPU 绘制，文字使用 DirectWrite。主卡与设置面板按需请求绘制帧；在支持的显示器上，动画可按 165 Hz 的目标节拍调度。这不是实测帧率或零 CPU 占用保证。

关闭模块并应用后，程序会清理对应的内存缓存并释放旧画布，下一次绘制按需分配。关闭提醒会停止监听和通知库检查。保存在磁盘上的待办、歌词缓存和额度配置不会因此删除。

## 许可与致谢

项目许可证见 [LICENSE（GNU GPL v3）](LICENSE)。

- [windows-rs](https://github.com/microsoft/windows-rs)：提供 Rust 调用 Windows API 所用的绑定。
- **Inter** 和 **IBM Plex Sans**：程序内嵌两个字族的 Regular、SemiBold 字重，均使用 SIL Open Font License 1.1。见 [Inter 版权与许可](assets/fonts/Inter-OFL.txt) 和 [IBM Plex Sans 版权与许可](assets/fonts/IBMPlexSans-OFL.txt)。
