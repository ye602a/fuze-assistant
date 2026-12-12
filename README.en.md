<p align="center"><a href="README.md">简体中文</a> · <strong>English</strong></p>

<p align="center"><img src="docs/assets/fuze-banner.png" alt="FUZE — Native ARAM Mayhem Companion" width="100%" /></p>

<h1 align="center">FUZE</h1>
<p align="center"><strong>Pick Smarter in Champ Select · Spot God-Roll Augments at a Glance</strong></p>
<p align="center">League of Legends: ARAM Mayhem Companion · Rust Native · Windows x64 · Simplified Chinese UI · Open Source</p>
<p align="center">
  <a href="https://github.com/ye602a/fuze-assistant/releases/latest"><strong>Download Latest</strong></a>　·　
  <a href="docs/PLAYER_GUIDE.md">Player Guide (中文)</a>　·　
  <a href="https://github.com/ye602a/fuze-assistant/releases">Releases</a>　·　
  <a href="https://github.com/ye602a/fuze-assistant/issues">Report an Issue</a>
</p>

No bulky black windows, no browser bloat, and zero game injection. FUZE delivers native Hextech-styled overlays right where you need to decide — and gets out of the way the moment you click.

---

## In-Game Augment Crowns: Instant Clarity for 3- & 4-Card Offers

When augment cards appear, FUZE floats transparent **Hextech crown banners** cleanly above each card without blocking clicks or reroll buttons, disappearing the moment you pick or close the screen.

![FUZE native Direct2D in-game augment crown overlay](docs/assets/homepage/hextech-popup.png)

| At-a-Glance Cue | How It Helps |
| --- | --- |
| **Breaking-Out S / A / B / C Diamond Tiers** | Per-champion win-rate grading with brushed-gold highlighting for the best pick and clear low-sample labels. |
| **Signature God-Rolls & Synergy Routes** | Flags champion-defining augments and tracks observed combo chains with smooth reroll transitions. |
| **Live 10-Player Matchup & Build Pivots** | Reads the enemy team composition (tanks, heavy healing, burst) and quest item cues into concise tips. |
| **Reroll Value & Tooltip-Occlusion Immunity** | Estimates pool reroll EV, warns on mutually exclusive mechanics, and **stays rock-steady even when hovering a card pops up League's native detail tooltip over neighboring cards**. |

---

## Champ Select: In-Place Choice Crowns, Top Bench Grab & Docked Wing

![FUZE in-place Champ Select Choice Crowns and unified Top Bench Winrate + Grab strip](docs/assets/homepage/champ-crown.png)

- **In-Place 2-/3-Pick Choice Crowns**: Anchored directly beneath League's hero cards with S/A/B/C tier, win rate, and lead delta. The side wing stays cleanly collapsed until you lock in, eliminating flicker while hovering cards.
- **Unified Top Bench Win Rates + Instant Grab**: Zero-overlap win-rate micro-badges paired with chamfered **[抢]** buttons directly under bench portraits (with gold highlights for S-tier upgrades). Click to auto-grab; click again or press **F9** to stop.
- **Magnetic Docked Wing + One-Click Item Sets**: Unfolds flush beside the League client once locked, showing core augments and ARAM Mayhem builds with one-click shop import while auto-tucking the main workbench.

---

## Clean Native Hextech Workbench

<p align="center"><img src="docs/assets/homepage/home.png" alt="FUZE native Slint workbench" width="880" /></p>

- **All Key Signals on One Screen**: Client link, recognition engine, data patch, live synced cards, and quick toggles right on the home view.
- **Built-In Background Updates**: Check and apply incremental updates inside Settings without manually re-downloading full installers.

---

## Quick Start

Open the [latest release](https://github.com/ye602a/fuze-assistant/releases/latest):

| Option | Steps |
| --- | --- |
| **Installer (Recommended)** | Download `FUZE-Setup-…-windows-x64.exe`, install, and launch via the FUZE shortcut. |
| **Portable ZIP** | Download `FUZE-…-windows-x64.zip`, extract the full folder, and run `FUZE.exe`. |
| **Existing FUZE** | Open Settings → Data & Updates to upgrade in-place and restart. |

> **Notes**: Targets **Windows x64 with Simplified Chinese game text**. Required VC++ runtime DLLs are bundled in-app (no separate install needed). Binaries are currently unsigned; GitHub's `Source code` archives are source snapshots, not runnable builds.

---

## Why FUZE · Technical Highlights

Built from the ground up for speed, visual craft, and strict safety boundaries:

- **100% Native Rust Architecture (Zero Electron / Zero Embedded Browser)**: Core service, recognition pipeline, Slint desktop workbench, and Direct2D / DirectWrite transparent overlays compile to lean native Windows binaries with minimal memory footprint and instant startup.
- **Non-Intrusive Layered Overlays**: Pure click-through Win32 layered windows — **no DLL injection, no game memory reads, no client file tampering**, with native support for borderless fullscreen, multi-monitor setups (including negative coordinates), and Alt+Tab auto-hide.
- **Async Non-Blocking Recognition Pipeline**: Fast pixel-gating for open/occlusion/close states decoupled from an isolated DirectML GPU-accelerated OCR worker process, guaranteeing rapid dismissal and zero stale-frame writebacks.
- **Event-Driven LCU WebSocket Sync**: Topic-scoped incremental client subscriptions keep bench grabs and Champ Select crowns ready the instant you enter the lobby.
- **Modern Concurrent Updater & Data Sync**: Built on WinHTTP connection pooling + HTTP/2 + file-level content-addressed delta reuse (6-way parallel delta fetch, automatic baseline space reclamation) and 8-way parallel champion data syncing.

---

## Data & Privacy

- Core statistics come from [ARAMKit](https://aramkit.cn/), supplemented by Tencent 101 when available; champion-specific evidence takes priority and cross-champion routes are labeled separately.
- Screen recognition runs **100% locally** with zero automatic uploads of accounts or gameplay captures. Redacted diagnostic reports are exported only when requested.

See the [player guide (Chinese)](docs/PLAYER_GUIDE.md) and [acknowledgements](THANKS.md) for more details.

---

<p align="center">
  <a href="https://github.com/ye602a/fuze-assistant/releases/latest">Download FUZE</a> ·
  <a href="docs/PLAYER_GUIDE.md">Player Guide (中文)</a> ·
  <a href="THANKS.md">Acknowledgements</a> ·
  <a href="https://github.com/ye602a/fuze-assistant/issues">Report an Issue</a>
</p>
