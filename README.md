<p align="center"><strong>简体中文</strong> · <a href="README.en.md">English</a></p>

<p align="center"><img src="docs/assets/fuze-banner.png" alt="符择 FUZE — 海克斯大乱斗助手" width="100%" /></p>

<h1 align="center">符择 FUZE</h1>
<p align="center"><strong>原生顶栏皇冠提示 · 瞬时抢英雄 · 一键导装备</strong></p>
<p align="center">《英雄联盟》海克斯大乱斗助手 · Rust 原生 · Windows x64 · 简体中文界面</p>
<p align="center"><a href="https://github.com/ye602a/fuze-assistant/releases/latest"><strong>下载最新版</strong></a>　·　<a href="docs/PLAYER_GUIDE.md">使用指南</a>　·　<a href="https://github.com/ye602a/fuze-assistant/releases">更新记录</a>　·　<a href="https://github.com/ye602a/fuze-assistant/issues">反馈问题</a></p>

强化符文弹出时，FUZE 在游戏三卡（及四选一）正上方贴合悬浮**透明海克斯皇冠提示条**，不遮挡卡面与重随按钮。一眼看清 **S / A / B / C 评级、核心天胡神卡、组合搭配、敌方阵容克制、出装转折与重随期望**；选卡或关闭后迅速隐去，照常在游戏内操作即可。

![FUZE 局内海克斯皇冠提示条：S/A/B/C 菱形评级、天胡组合、敌方克制与大白话说明](docs/assets/homepage/hextech-popup.png)

<p align="center"><sub>原生 Direct2D / DirectWrite 局内皇冠提示离线预览，数值为固定样例，不代表当前补丁实时统计。</sub></p>

## 局内皇冠提示：一眼做决策

| 提示信息 | 帮你判断什么 |
| --- | --- |
| **S / A / B / C 菱形评级** | 按当前英雄的胜率与样本快速分级；本组优选自动金色高亮，低样本明确标出，不误导判断。 |
| **核心神卡与天胡组合** | 自动识别本英雄的核心玩法神卡与高胜率组合（支持当前已选前置 + 后续搭配线索）；重随切换时附带平滑过渡动画。 |
| **敌方阵容与出装转折** | 读取实时对局敌方阵容（如多坦 / 多回血 / 高爆发）与任务装备提示，直接给出通俗中文建议。 |
| **重随决策与冲突提醒** | 基于当前英雄符文池组合期望评估是否建议重随；遇到「回归基本功」封印大招等互斥机制时主动置顶预警。 |

皇冠提示自动对齐英雄联盟游戏窗口（支持无边框与副屏），切出游戏（Alt+Tab / 最小化）自动隐藏，选卡或关屏后迅速消失，不抢焦点、不遮挡游戏点击。

## 从选人到出装，一个窗口全搞定

<p align="center"><img src="docs/assets/homepage/champion-select.png" alt="选人界面：上方我方五人阵容，下方公共候选池，展示英雄头像、称号和胜率" width="420" /></p>
<p align="center"><sub>原生 Slint 选人预览；图中数据仅用于展示布局。</sub></p>

- **阵容诊断与英雄排行**：顶部展示我方五人阵容与缺口提示，下方按胜率排列候选池；二选一 / 三选一按客户端顺序呈现。
- **瞬时备战席「抢」**：进入选人即刻就绪，在公共池点击「抢」自动等待换取目标英雄，再次点击或按 **F9** 随时停止。
- **海克斯出装一键进商店**：挑选适配当前英雄的海克斯大乱斗出装方案，一键导入游戏商店的**装备方案**，局内直接购买。

## 现代海克斯工作台

<p align="center"><img src="docs/assets/homepage/home.png" alt="FUZE 主工作台：客户端连接、识别引擎、数据版本、实时三卡同步与运行日志" width="880" /></p>
<p align="center"><sub>原生 Slint 主界面离线预览，连接状态和数据版本为示例。</sub></p>

- **状态一眼明了**：客户端连接、识别引擎、数据版本与实时同步三卡集中呈现在主工作台，常用开关一键直达。
- **精简偏好设置**：去除冗余技术选项，保留窗口行为、自动出装、快捷键、数据更新与脱敏反馈等核心功能。

## 下载与开始使用

打开[最新正式发布页](https://github.com/ye602a/fuze-assistant/releases/latest)，按需选择：

| 使用方式 | 操作 |
| --- | --- |
| **安装包** | 发布页提供 Setup 时，下载 `FUZE-Setup-…-windows-x64.exe`，安装后从快捷方式启动。 |
| **便携包** | 下载 `FUZE-…-windows-x64.zip`，完整解压到独立目录后双击 `FUZE.exe`。 |
| **已有 FUZE** | 在「偏好设置 → 数据与更新」检查程序更新并一键覆盖重启。 |

登录英雄联盟后启动 `FUZE.exe`，在首页确认客户端显示「已连接」即可进入海克斯大乱斗。所需 VC++ 运行库 DLL 已随包内置，无需单独安装；安装包暂未进行代码签名。GitHub 的 `Source code` 压缩包为源码，不是可运行程序。

## 数据与隐私边界

- **统计透明且口径清晰**：英雄、强化、组合与海斗出装数据主要来自 [ARAMKit](https://aramkit.cn/)，腾讯 101 提供可用版本的补充推荐；本英雄统计优先，跨英雄路线单独标注，不混用不同来源与批次。
- **纯本地识别，不上传个人数据**：Rust 原生服务 + 异步非阻塞识别管线，截图与 OCR 全程在本机完成；需排障时可导出脱敏 JSON 反馈，或手动授权开启 GitHub 诊断报告。

更多说明见[玩家指南](docs/PLAYER_GUIDE.md)和[数据来源与致谢](THANKS.md)。

---

<p align="center"><a href="https://github.com/ye602a/fuze-assistant/releases/latest">下载 FUZE</a> · <a href="docs/development/README.md">开发资料</a> · <a href="THANKS.md">致谢与第三方说明</a> · <a href="https://github.com/ye602a/fuze-assistant/issues">反馈问题</a></p>
