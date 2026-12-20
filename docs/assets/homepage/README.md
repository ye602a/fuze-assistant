# 首页图片来源

- `ingame-augment-crown.jpg`：实机 16:9 嚎哭深渊海克斯三卡界面与 `rust/ui-lab` 原生 Direct2D 透明皇冠叠层的合成展示图（无玩家昵称）。
- `ingame-tab-threat.jpg`：实机 16:9 嚎哭深渊 Tab 计分板与原生 Direct2D 敌方侧金轨贴边冠条的合成展示图（全部 10 位召唤师昵称已局部高斯模糊脱敏）。
- `ingame-champ-select.jpg`：实机客户端选人界面与原位二选一皇冠、队友胜率微标、顶部均胜率及 `[抢]` 按钮的合成展示图（召唤师昵称与聊天区 Riot ID 已局部脱敏）。
- `hextech-popup.png`：由 `rust/ui-lab` 原生 Direct2D / DirectWrite 局内皇冠渲染器在离线合成样例下生成（展示超大破框黑体 S/A/B/C 菱形徽章、天胡组合与敌方克制提示布局），并叠加暗色海克斯展示底板以便在 GitHub 浅色/深色主题下均保持清晰可读。
- `tab-threat-crown.png`：由 `rust/ui-lab` 原生 Direct2D / DirectWrite Tab 贴边冠条渲染器在离线合成样例下生成（展示单卡、组合与疑似共享图标三类敌方天胡提醒，并焊接至暗色海克斯计分板顶轨展示底板），不含真实玩家 ID 或对局截图。
- `champ-crown.png`：由 `rust/ui-lab` 原生 Direct2D 选人皇冠与 GDI 切角 `[抢]` 按钮在离线合成样例下生成，展示二选一原位海克斯皇冠与顶部零重叠备选胜率微标及 `[抢]` 按钮。
- `home.png`：由 `rust/ui-lab` 原生 Slint 主工作台在离线合成样例下生成，展示客户端连接、识别引擎、数据版本与实时同步三卡区域。
- `champion-select.png`：由 `rust/ui-lab` 原生 Slint 选人参考浮窗在离线合成样例下生成。
- 首页顶部横幅沿用上级目录 `fuze-banner.png`。

所有首页配图均为原生界面的固定离线合成样例，不含真实玩家账号、对局截图或旧版 Electron 画面；图中版本与胜率数值仅用于布局演示。
