# 开发资料

[玩家首页](../../README.md) · [玩家指南](../PLAYER_GUIDE.md) · [贡献约定](../../AGENTS.md) · [致谢](../../THANKS.md)

## 代码结构与版本边界

当前应用版本以 `rust/app-version.txt` 为准，正式发布以 GitHub Releases 为准。历史 Electron 源码已归档于 `v0.6.3` 标签，当前分支为纯 Rust 原生架构。

| 目录 | 职责 |
| --- | --- |
| `rust/crates/fuze-contract` | 共享数据契约、卡位几何（3 卡 / 4 卡）与父子进程二进制协议（`FZA1/FZA4`、`FZI3/FZI4`） |
| `rust/crates/fuze-capture` | DXGI Desktop Duplication 与 GDI 回退采集、多屏 `ClientViewport`、像素门控与选卡像素采样 |
| `rust/crates/fuze-lcu` | 本地 LCU 只读认证发现、按主题增量刷新 WebSocket、Live Client Data 与备战席换人控制 |
| `rust/crates/fuze-data` | 本地数据校验加载、强化评分、核心神卡、组合期望重随、敌方阵容诊断、出装协同与可热更机制规则 |
| `rust/crates/fuze-ocr` | 隔离 OCR 子进程（PaddleOCR ONNX + DirectML/CPU 回退、`TitleReuse` 及实验性 4090 图标编码器） |
| `rust/crates/fuze-runtime` | 有限状态机调度（等级/死亡门控、`ScreenGate`、`Session` 票据与过期丢弃） |
| `rust/crates/fuze-worker-host` | 异步非阻塞识别管线、托管安装/原地更新、战绩缓存、脱敏诊断导出与桌面宿主控制器 |
| `rust/ui-lab` | Slint 主工作台/选人窗/战绩复盘，以及 Direct2D / DirectWrite 局内皇冠提示（`direct.rs` + `direct/{crown_draw,review_suite}.rs`） |
| `scripts/`、`tests/unit/` | 数据准备、隔离打包、VC++ CRT 校验、发布流程与 53 项 Node 契约单元测试 |

## 构建与测试

构建环境需要 Rust MSVC 工具链、MSVC C++ 构建工具与 Windows SDK。

- **格式检查与 Rust 单元测试**：
  - `cargo fmt --manifest-path rust/Cargo.toml --all -- --check`
  - `cargo fmt --manifest-path rust/ui-lab/Cargo.toml --all -- --check`
  - `cargo test --manifest-path rust/Cargo.toml --workspace --offline --locked`
  - `cargo test --manifest-path rust/ui-lab/Cargo.toml --config "profile.test.package.fuze-ui-lab.debug=0" --offline -j 1`
- **Node 契约与打包策略测试**：
  - `node --test tests/unit/*.test.mjs`
- **数据准备与离线 Release 打包**：
  - `scripts/build-rust-with-evidence.ps1 -Offline`（输出 Release 可执行文件及构建回执）
  - `node scripts/package-rust-preview.mjs`（生成隔离便携包并自动运行 `--check-bundle`、`--check-launch`、`--desktop-smoke` 三重自检）
  - `node scripts/bundle-rust-crt.mjs <bundleDir> C:\Windows\System32`（注入已校验的 VC++ CRT DLL）

## 发布与 CI 约束

- `rust-prototypes.yml`：Rust 核心工作区契约、采集、OCR 与宿主测试。
- `ui-framework-lab.yml`：Slint 界面与 Direct2D 皇冠渲染测试。
- `release-windows.yml`：仓库源码与 Node 契约单元测试。
- `publish-rust.yml`：仅从 `master` 手动触发的正式编号发布流程。发版时须同步更新 `rust/app-version.txt`、`installer/rust-setup.iss` 与 `docs/RELEASE_NOTES.md`。
- `rust-preview` 标签作为已安装客户端的固定更新频道入口保留，请勿删除或重命名。
- 严禁提交真实玩家日志、账号凭据、个人截图或本机配置。
