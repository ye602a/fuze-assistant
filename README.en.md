<p align="center"><a href="README.md">简体中文</a> · <strong>English</strong></p>

<p align="center"><img src="docs/assets/fuze-banner.png" alt="FUZE — an ARAM Mayhem companion" width="100%" /></p>

<h1 align="center">FUZE</h1>
<p align="center"><strong>Native Top-Bar Hextech Crowns · Instant Bench Grab · One-Click Item Sets</strong></p>
<p align="center">League of Legends: ARAM Mayhem companion · Rust Native · Windows x64 · Simplified Chinese UI</p>
<p align="center"><a href="https://github.com/ye602a/fuze-assistant/releases/latest"><strong>Download latest</strong></a>　·　<a href="docs/PLAYER_GUIDE.md">Player guide (中文)</a>　·　<a href="https://github.com/ye602a/fuze-assistant/releases">Release notes</a>　·　<a href="https://github.com/ye602a/fuze-assistant/issues">Report an issue</a></p>

When augment cards appear in-game, FUZE renders transparent **Hextech crown overlays** cleanly above the three (or four) cards without blocking clicks or reroll buttons. Assess **S / A / B / C tier badges, core signature augments, combination routes, enemy comp matchup tips, build pivots, and reroll advice** at a glance — and the overlay dismisses automatically the moment you pick or close the screen.

![FUZE native Direct2D crown overlay with S/A/B/C badges, combo tips, and enemy matchup advice](docs/assets/homepage/hextech-popup.png)

<p align="center"><sub>Offline preview of the native Direct2D / DirectWrite crown overlay with fixed example data.</sub></p>

## In-Game Crown Overlay

| Indicator | What it tells you |
| --- | --- |
| **S / A / B / C Diamond Tiers** | Instant per-champion win-rate grading with gold highlight for the preferred card and explicit small-sample markers. |
| **Signature & Combo Routes** | Highlights champion-defining augments and observed synergy routes (current + follow-up targets) with smooth reroll transitions. |
| **Enemy Matchup & Build Pivots** | Reads live enemy team composition (tanks, heavy healing, burst) and quest/item build cues into concise plain-Chinese hints. |
| **Reroll EV & Conflict Warnings** | Estimates pool reroll value and raises top-priority warnings for mutually exclusive mechanics (e.g., ultimate-sealing conflicts). |

The overlay aligns to the active League game window (including borderless and secondary monitors), hides automatically on Alt+Tab or minimize, and clears rapidly via an async non-blocking pixel-gate + OCR pipeline.

## Champion Select & Shop Import

<p align="center"><img src="docs/assets/homepage/champion-select.png" alt="Champion-selection preview showing allied lineup, shared pool and win rates" width="420" /></p>
<p align="center"><sub>Offline native Slint preview with example data.</sub></p>

- **Lineup & Pool Comparison**: Allied roster on top with comp cues, candidate pool sorted by win rate below, preserving client order for 2- and 3-choice prompts.
- **Instant Bench Grab**: Click the grab button on any bench champion as soon as Champ Select opens; click again or press **F9** to stop.
- **One-Click Item Sets**: Import ARAM Mayhem builds directly into the in-game shop's **Item Sets**.

## Native Hextech Workbench

<p align="center"><img src="docs/assets/homepage/home.png" alt="FUZE native Slint workbench showing live status, synced augment cards, quick toggles and runtime log" width="880" /></p>
<p align="center"><sub>Offline preview of the native Slint workbench.</sub></p>

## Download & Start

Open the [latest release](https://github.com/ye602a/fuze-assistant/releases/latest):

| Option | How to use |
| --- | --- |
| **Installer** | Download `FUZE-Setup-…-windows-x64.exe`, install, and launch via the FUZE shortcut. |
| **Portable ZIP** | Download `FUZE-…-windows-x64.zip`, extract the full archive, and run `FUZE.exe`. |
| **Existing FUZE** | Check for updates under Settings → Data & Updates for in-place upgrade and restart. |

FUZE targets **Windows x64 with Simplified Chinese game text**. Required VC++ runtime DLLs are bundled; binaries are currently unsigned. GitHub's `Source code` archives are source snapshots, not runnable builds.

## Data & Privacy

- Main champion, augment, synergy, and item data come from [ARAMKit](https://aramkit.cn/), supplemented by Tencent 101 when available; champion-specific evidence takes precedence and cross-champion routes are labeled separately.
- Recognition runs locally in Rust with zero automatic screenshot uploads. Troubleshooting exports a redacted JSON report on demand; optional GitHub issue reporting requires explicit user authorization.

See the [player guide (Chinese)](docs/PLAYER_GUIDE.md) and [acknowledgements](THANKS.md) for details.

---

<p align="center"><a href="https://github.com/ye602a/fuze-assistant/releases/latest">Download FUZE</a> · <a href="docs/development/README.md">Developer docs</a> · <a href="THANKS.md">Acknowledgements</a> · <a href="https://github.com/ye602a/fuze-assistant/issues">Report an issue</a></p>
