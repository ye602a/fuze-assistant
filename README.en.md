<p align="center"><a href="README.md">简体中文</a> · <strong>English</strong></p>

<p align="center"><img src="docs/assets/fuze-banner.png" alt="FUZE — Native ARAM Mayhem Companion" width="100%" /></p>

<h1 align="center">FUZE</h1>
<p align="center"><strong>Win Champ Select · Pick God-Roll Augments · Spot Enemy High-Rolls on Tab</strong></p>
<p align="center">League of Legends: ARAM Mayhem Companion · Pure Rust Native · Windows x64 · Simplified Chinese UI · Zero Injection</p>
<p align="center">
  <a href="https://github.com/ye602a/fuze-assistant/releases/latest"><strong>Download Latest</strong></a>　·　
  <a href="docs/PLAYER_GUIDE.md">Player Guide (中文)</a>　·　
  <a href="https://github.com/ye602a/fuze-assistant/releases">Releases</a>　·　
  <a href="https://github.com/ye602a/fuze-assistant/issues">Report an Issue</a>
</p>

No bulky windows, no browser bloat, and zero game injection. FUZE renders native Hextech overlays welded right onto League's own UI — appearing exactly when you decide and vanishing the moment you click.

| Native UI Integration | Pure Rust Speed | Objective Stats Only | Strictly Non-Intrusive |
| --- | --- | --- | --- |
| Anchored to hero cards, augment cards & Tab rail | Zero Electron / browser overhead | Empirical Bayes (`n ≥ 500`), zero guesswork | No injection, no memory reads, 100% local |

---

## 1. In-Game Augment Crowns (3- & 4-Card Offers)

Transparent **Hextech crowns** float cleanly above every augment card without blocking clicks or reroll buttons, dismissing instantly once picked.

![FUZE native Direct2D in-game augment crown overlay](docs/assets/homepage/ingame-augment-crown.jpg)

- **Breaking-Out S / A / B / C Diamond Tiers**: Per-champion win rates and sample grading with gold best-pick highlights and honest low-sample tags.
- **Signature God-Rolls & Combo Chains**: Flags champion-defining augments and tracks owned synergy paths with smooth reroll transitions.
- **Live Matchup & Conflict Cues**: Reads the 10-player comp (heavy tanks, healing, burst) and quest build pivots while pinning mutually exclusive warnings.
- **Tooltip-Occlusion Immunity**: Holds steady even when hovering a card pops League's native detail tooltip over adjacent cards; strictly isolated from Stat Anvils.

---

## 2. Tab Scoreboard Enemy God-Roll Crown

Holding `Tab` automatically welds a low-profile **Hextech crown directly onto the enemy half of League's Tab scoreboard top gold border** whenever an opponent hits a statistically outrageous augment or combo.

![FUZE Tab-rail docked enemy threat crown in-game](docs/assets/homepage/ingame-tab-threat.jpg)

- **Docked to the Enemy Rail**: Red side docks to the left rail, Blue side to the right rail — clear of the center medallion, equalizer bars, and third-party meters; auto-retracts after 4.5s.
- **Pure Objective Empirical Bayes (`n ≥ 500`)**: Flags high-confidence single god-rolls and 2-augment combos separately; shared-artwork augments degrade honestly to `"Suspected"` candidates.
- **Zero Idle Cost**: Runs once per Tab hold (`≥ 150ms`) with release cooldown — zero captures and zero overhead during fights.

---

## 3. Champ Select: In-Place Crowns, Bench `[抢]` & Docked Wing

![FUZE in-place Champ Select Choice Crowns, ally win rates & Top Bench Grab](docs/assets/homepage/ingame-champ-select.jpg)

- **In-Place 2-/3-Pick Crowns**: Anchored directly beneath League's hero cards with tier, win rate, and delta; the side wing stays collapsed before lock-in to prevent hover flicker.
- **Zero-Overlap Ally/Bench Win Rates + Instant Grab**: Clean badges under portraits with S-tier gold highlights and one-click auto-grab (`F9` to stop anytime).
- **Magnetic Docked Wing + One-Click Item Sets**: Unfolds flush beside the client once locked with core augments and one-click shop build import.

---

## 4. Clean Workbench & Quick Start

<p align="center"><img src="docs/assets/homepage/home.png" alt="FUZE native Slint workbench" width="820" /></p>

Open the [latest release](https://github.com/ye602a/fuze-assistant/releases/latest):

| Option | Steps |
| --- | --- |
| **Installer (Recommended)** | Download `FUZE-Setup-…-windows-x64.exe`, install, and launch via shortcut. |
| **Portable ZIP** | Download `FUZE-…-windows-x64.zip`, extract to its own folder, and run `FUZE.exe`. |
| **In-App Updates** | Update incrementally inside Settings; the native Direct2D updater preserves downloads on retry and includes a built-in one-click **Close FUZE** helper if files are locked. |

> **Notes**: Targets **Windows x64 with Simplified Chinese game text**. Required VC++ runtime DLLs are bundled in-app. Binaries are currently unsigned; GitHub's `Source code` archives are source snapshots, not runnable builds.

---

## Why FUZE · Technical Highlights

- **100% Native Rust**: Core service, recognition pipeline, Slint workbench, and Direct2D/DirectWrite overlays compile to lean native Windows binaries.
- **Non-Intrusive Layered Rendering**: Click-through Win32 layered windows — **no DLL injection, no memory reads, no client file tampering**, with full borderless, multi-monitor (negative coords), and Alt+Tab auto-hide support.
- **Async Vision & DirectML GPU OCR**: Fast pixel gating, isolated GPU-accelerated OCR worker, and hookless HUD-diff pick tracking for rapid dismissal and zero stale-frame bleed.
- **Event-Driven LCU WebSocket Sync**: Topic-scoped client subscriptions keep Champ Select crowns and bench grabs instant from frame one.
- **Concurrent Delta Updater & Diagnostics**: HTTP/2 pooled 6-way delta updates, 8-way parallel champion data sync, automatic anomaly snapshots, and `Ctrl+Shift+F10` on-demand capture.

---

## Data & Privacy

- Core statistics come from [ARAMKit](https://aramkit.cn/), supplemented by Tencent 101 when available; champion-specific evidence always takes priority.
- Recognition runs **100% locally** with zero automatic uploads of accounts or gameplay captures. Redacted diagnostic bundles are exported only when requested.

See the [player guide (Chinese)](docs/PLAYER_GUIDE.md) and [acknowledgements](THANKS.md) for details.
