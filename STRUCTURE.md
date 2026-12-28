# Cattleya 项目地图

当前实现的决策记录位于 `.agents/notes/implemented/`。本地若有 `PROGRESS.md`，可查阅近期验收记录。

## Cattleya 源码与公开文档

- `src/main.rs`：程序入口、窗口初始化、消息分派；`src/config.rs`：配置加载、旧版迁移、显式重载与落盘。
- `src/settings/`：设置窗的布局、绘制、输入与各配置页；`src/settings/welcome.rs` 复用设置窗组件绘制首次启动引导；`src/render/`：画布、文字和各形态的绘制。`src/runtime.rs`、`src/smtc*`、`src/audio.rs` 等负责运行态、媒体会话和音频。
- `Cargo.toml`、`build.rs`、`.github/`：构建与 CI；`assets/` 中跟踪了图标、字体等资源。
- `README.md`、`CHANGELOG*.md`、`LICENSE`：用户说明、公开更新日志与许可。

## 开发资料与本地产物

- `.agents/notes/`：决策记录；`implemented/` 是现行实现，`proposed/` 是待评审开发提案。
- `AGENTS.md` 是私有开发约定，已忽略；`PROGRESS.md`、`SPEC.md`、`design/` 也已忽略，其中旧规格和设计图不要当成现行实现。
- `target/` 是可重建的 Cargo 输出；`release-test/` 保存以前的实测产物，本轮不动；`.alma-snapshots/` 是本地快照。
- `Cargo.lock`、`assets/readme/` 和 `tools/` 当前有未跟踪内容，不在已提交的项目基线内。`tools/cattleya-lab/` 用于隔离验证；`tools/floatune-lab.html` 已忽略。
- `gemini-web/` 是独立仓库，不属于 Cattleya 本体。
