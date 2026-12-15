<p align="center">
  <img src="assets/yal.svg" width="96" height="96" alt="YAL — Yet Another Launcher" />
</p>

<h1 align="center">YAL</h1>

<p align="center">
  <strong>A fast, pure-Rust Win32 + Direct2D keyboard launcher for Windows 10 and 11.</strong><br/>
  No Electron. No WebView2. No Node runtime. Single native binary.
</p>

<p align="center">
  <a href="https://github.com/Abinanthan-CG/yal/releases/latest"><img src="https://img.shields.io/github/v/release/Abinanthan-CG/yal?style=flat-square&color=2563eb" alt="Latest Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/Abinanthan-CG/yal?style=flat-square" alt="License: AGPL-3.0-only" /></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011%20(x64%20%26%20ARM64)-0078D4?style=flat-square" alt="Windows 10 and 11 (x64 and ARM64)" />
  <img src="https://img.shields.io/badge/Built%20with-Rust%20%2B%20Direct2D-dea584?style=flat-square" alt="Built with Rust and Direct2D" />
</p>

<p align="center">
  <img src="assets/screenshots/launcher.png" width="760" alt="YAL keyboard launcher showing Quicklinks with inline Tab arguments and built-in Commands" />
</p>

---

**YAL** (*Yet Another Launcher*) is a fast, lightweight native Windows keyboard launcher
built in pure Rust on Win32, Direct2D, DirectWrite, and SQLite.

Press one key, type what you want, press <kbd>Enter</kbd>. YAL finds the app,
file, calculation, clipboard entry, snippet, emoji, window, or setting you meant
in milliseconds and puts it in front of you.

```text
Alt + Space       Open / toggle the palette
Ctrl + Space      Alternative open shortcut
↓ (Compact mode)  Unfold suggestions without leaving the keyboard
Ctrl + ,          Open standalone native Settings window
Ctrl + K          Open contextual Action Panel for any item
Ctrl + I          Toggle Master-Detail info & preview pane
Tab / Shift+Tab   Fill inline Quicklink arguments or drill into folders
Ctrl + Alt + L    Screen Translate Lens (seamless in-place overlay)
Ctrl + Alt + T    Screen OCR & QR code capture
Ctrl + Alt + X    Pixel-magnifier Color Picker
```

---

## Screenshots

<p align="center">
  <img src="assets/screenshots/lens-translate.png" alt="YAL Screen Translate Lens translating Spanish UI text seamlessly in place to English with harmonic background inpainting" /><br/>
  <sub><strong>Screen Translate Lens (<code>Ctrl+Alt+L</code>)</strong> — pure-Rust harmonic inpainting &amp; borderless in-place translation over gradients, sidebars, buttons &amp; imagery</sub>
</p>

<table>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/settings.png" alt="Standalone two-pane native Direct2D Settings window with 9 mood theme presets and Compact/Expanded cards" /><br/>
      <sub><strong>Native Settings Window (<code>Ctrl+,</code>)</strong> — 9 contrast-calibrated mood themes, Compact/Expanded modes &amp; live search</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/onboarding.png" alt="Interactive 5-step Direct2D First-Run Onboarding Wizard" /><br/>
      <sub><strong>First-Run Onboarding Wizard</strong> — 5-step native Direct2D welcome &amp; setup guide (<code>--onboarding</code>)</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/calculator.png" alt="Live Calculator and Currency Converter hero card" /><br/>
      <sub><strong>Swiss-Army Calculator</strong> — live currency, unit, date &amp; expression hero cards</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/emoji.png" alt="2D Color Emoji and Symbol Picker rendered via GPU sprite atlas" /><br/>
      <sub><strong>2D Color Emoji &amp; Symbol Picker</strong> — instant pre-warmed GPU sprite atlas for 3D Fluent emojis &amp; symbols</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/window-management.png" alt="Window Management commands" /><br/>
      <sub><strong>Window Management</strong> — 40 native snap, tile, center &amp; display-move commands</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/launcher.png" alt="Launcher Quicklinks and Commands" /><br/>
      <sub><strong>Quicklinks &amp; Commands</strong> — inline <code>Tab</code> arguments, aliases &amp; frecency ranking</sub>
    </td>
  </tr>
</table>

---

## Features (v1.3.0)

- **Instant-Wake Pure-Native Architecture:** Keeps the Direct2D/DirectWrite renderer warm across hides with immediate DWM presentation (`D2D1_PRESENT_OPTIONS_IMMEDIATELY`) and non-blocking startup pre-warming (`WM_APP_PREWARM`), eliminating cold-wake page-fault stalls (~7 ms palette reveal, ~13–19 ms sub-screen opens, 0% idle CPU).
- **Native Win32 + Direct2D UI, Mood Themes & First-Run Onboarding:** Hardware-accelerated rendering with dual-layer subtle gradients, `Segoe UI Variable` / `Cascadia Mono` typography with Windows 10 fallback, `0.5px` HiDPI hairlines, 9 contrast-calibrated mood themes (`Auto`, `Obsidian`, `Porcelain`, `Nordic`, `Ember`, `Midnight`, `Rose Mist`, `Glacier`, `Amber Dusk`), **Compact** or **Expanded** window mode, ambient floating HUD notifications (with fullscreen game/presentation suppression), and an interactive 5-step Direct2D First-Run Onboarding Wizard (`Show Welcome Guide` / `--onboarding`).
- **Standalone Two-Pane Native Settings Window (`Ctrl+,`):** Pure-Rust Direct2D/DirectWrite Settings window (destroyed on close) with 6 sidebar categories, live global cross-category search (`Ctrl+F`), 3×3 Theme Preset visual swatch cards, Compact/Expanded visual cards, live global hotkey capture, inline Windows DPAPI-masked API key & endpoint inputs, and instant live theme synchronization with the palette.
- **Seamless In-Place Screen Translate Lens (`Ctrl+Alt+L`):** Pure-Rust Google Lens-style full-screen overlay that erases original text strokes via ClearType-aware segmentation + Red-Black SOR harmonic background inpainting and renders translated text borderlessly in place with matched color, weight, alignment, 5-step DirectWrite condensation/reflow with zero overlapping boxes, `Space` peek-original, live `Tab` target-language switching, zero-setup Google Translate, and optional DPAPI-encrypted BYOK **DeepL** and **OpenAI-Compatible** endpoints.
- **Pure-Rust Neural Screen OCR & QR Decoder (`Ctrl+Alt+T`):** Built-in **PP-OCRv6 Small** neural OCR via pure-Rust RTen inference in an ephemeral `--ocr-worker` process (50+ languages, 0 MiB idle RAM) plus Windows WinRT OCR fallback with column/divider-aware grouping and pure-Rust QR decoding from any screen region or clipboard image (`Ctrl+Shift+O`) with Smart reflow vs. Raw mode (`Tab`).
- **Color Picker & Inspector (`Ctrl+Alt+X`):** Pixel-magnifier loupe with arrow-key precision nudging, `HEX` / `RGB` / `HSL` / `OKLCH` formats, persistent Color History, WCAG `AA`/`AAA` contrast ratios, and a 9-step shade ramp.
- **Instant App & Command Search:** Indexes Start Menu, App Paths, registry uninstall entries, and Microsoft Store / MSIX apps with real extracted Windows icons, frecency learning, favorites (`Ctrl+1..0`), `Ctrl+Down`/`Ctrl+Up` section jumping, and per-command hotkeys & aliases.
- **Fast Local File Search:** Background SQLite WAL + FTS5 trigram index across your user folders with a live overlapped Win32 `FileWatcher`, type filters, single-click preview with double-click / `Enter` open, folder drill-down (`Tab`), preview pane (`Ctrl+I`), Reveal in Explorer, and Recycle Bin support.
- **Swiss-Army Calculator:** Live arithmetic, units & compound measures, 159 fiat + 23 crypto currencies (live FX), DST-aware world clocks & date countdowns (`hours till 27 nov`, `days between ...`), variables & `ans`, color space transforms (`#hex` / `rgb` / `hsl`), statistics, finance, chemistry, and Calculator History.
- **Rich Clipboard History, Async Image Thumbnails, Editor & Paste Queue:** Captures text, links, emails, color swatches, files, and images (with off-lock fast-zlib PNG encoding and a priority background thumbnail worker + split LRU cache for instant opens), Today / Yesterday / Date grouping, pinning, filtering, scrollable/selectable preview text (`Ctrl+C` partial copy), multi-line clip editing (`Ctrl+E`), Clipboard Image OCR (`Ctrl+Shift+O`), and sequential `Paste Queue` (`Paste Next`).
- **Snippets & Auto-Expansion:** Markdown-backed snippets with `{clipboard}`, `{selection}`, `{date}`, `{time}`, `{uuid}`, `{cursor}`, `{argument}`, and nested `{snippet:...}` templates, plus background `!keyword` auto-expansion and Raycast snippet import.
- **2D Color Emoji & Symbol Picker:** Instant searchable emoji & symbol grid powered by a pre-warmed software-rasterized GPU sprite atlas (crisp Windows 11 3D Fluent color emojis and monochrome symbols with zero GPU tessellation spikes), frequent recents, pinning, and direct Unicode `SendInput` insertion without cluttering clipboard history.
- **Window Management & Switcher:** 40 native window tiling/snapping commands (halves, thirds, quarters, sixths, center, display moves, undo) plus live open-window switching.
- **Quicklinks, Quick Notes & Fallback Search:** Parameterized `{query}` Quicklinks with inline `Tab` argument pills, persistent Quick Notes, and always-on `Use "<query>" with...` fallback search commands.
- **Custom Commands & Shell Runner:** PowerShell, `cmd`, Git Bash, and WSL script commands running inside Win32 Job Objects, plus Raycast script-command import.
- **Power-User Input & Backup:** Optional `CapsLock` Hyperkey, live hotkey recorder, `tinycast://` deep links, and SHA-256 verified backup & restore.

---

## Installing

### Per-user installer (recommended)

Download `yal-setup-1.3.0-x64.exe` (or `-arm64.exe`) from the
[Releases page](https://github.com/Abinanthan-CG/yal/releases) and run it.

- Installs **per user** (`%LOCALAPPDATA%\Programs\yal`) — never asks for administrator rights.
- Offers optional Start Menu shortcut, Desktop shortcut, and Launch at Login.
- Registers the `tinycast://` link protocol for your user account only.
- Cleanly uninstallable from *Settings → Apps → Installed apps* while preserving your data in `%APPDATA%\yal` unless you choose to remove it.

Verify any release installer against `SHA256SUMS.txt`:

```powershell
Get-FileHash .\yal-setup-1.3.0-x64.exe -Algorithm SHA256
```

### Scoop

This repository serves directly as a Scoop bucket (supports both `x64` and `arm64`):

```powershell
scoop bucket add yal https://github.com/Abinanthan-CG/yal
scoop install yal/yal
```

### WinGet manifest

Validated multi-file WinGet manifests (`Abinanthan-CG.YAL`, schema `1.12.0`) live under
[`packaging/winget/manifests/a/Abinanthan-CG/YAL/1.3.0/`](packaging/winget/manifests/a/Abinanthan-CG/YAL/1.3.0/)
for local manifest testing (`winget install --manifest ...`) and submission to `microsoft/winget-pkgs`.

---

## Building from source

Requires the pinned Rust toolchain (`rust-toolchain.toml`, MSRV `1.94`) and [NSIS](https://nsis.sourceforge.io/) if building the installer.

```powershell
git clone https://github.com/Abinanthan-CG/yal.git
cd YAL
cargo build --release --bin yal
.\target\release\yal.exe --self-test
```

To build the release installer and `SHA256SUMS.txt`:

```powershell
cargo run --quiet -p xtask -- dist --arch x64
```

Artifacts are written to `dist/`. Full build notes live in [`docs/BUILD.md`](docs/BUILD.md).

---

## Repository layout

```text
crates/
  tc-core/          commands, launcher rows, deeplinks, identifiers
  tc-search/        fuzzy matching, folding, scoring, frecency ranking
  tc-apps/          Start Menu, registry, App Paths & MSIX app discovery
  tc-calc/          calculator engine (units, FX, dates, timezones, colors, finance)
  tc-clipboard/     clipboard history model, classification, paste queue & SQLite store
  tc-emoji/         color emoji catalog, search & favorites
  tc-snippets/      Markdown snippet library, template engine & Raycast import
  tc-files/         SQLite WAL + FTS5 trigram file indexer & scoped search
  tc-ocr/           pure-Rust PP-OCRv6 Small neural OCR (RTen) & layout block grouping
  tc-windows/       40 window-tiling commands & multi-monitor geometry
  tc-commands/      built-in command catalog, custom commands & Job Object shell runner
  tc-backup/        SHA-256 verified export/restore & Raycast import
  tc-palette/       screen stack, key chords, settings schema & compact/expanded policy
  tc-platform/      platform traits and deterministic test fakes
  tc-platform-win/  Win32 hotkeys, Hyperkey, snippet expander, clipboard, icons, WinRT OCR & FileWatcher
  tc-ui/            pure Win32 + Direct2D/DirectWrite palette, Emoji atlas, Lens inpainting, Settings, Onboarding & HUD
apps/
  yal/              single-binary Windows launcher (palette, tray, hotkeys, single instance)
  yal-ui-probe/     standalone Direct2D layout & render probe
assets/             official Launch Ring SVG (`yal.svg`, `yal-mark.svg`), PNG, ICO & screenshots
bucket/             live Scoop bucket manifest (`yal.json`)
installer/          per-user NSIS installer script (`yal.nsi`)
packaging/          WinGet multi-file manifests & templates, Scoop manifest template
xtask/              release packaging (`dist`) and self-test orchestration
```

---

## Licence & Attribution

Licensed under **AGPL-3.0-only** — see [`LICENSE`](LICENSE) and [`NOTICE.md`](NOTICE.md).
Portions of YAL's domain logic are derived from [Tinycast](https://github.com/abue-ammar/tinycast)
(AGPL-3.0); YAL is an independent project and is not affiliated with or endorsed by Tinycast.

## Documentation

- [`docs/BUILD.md`](docs/BUILD.md) — building from source & running smoke tests
- [`docs/SHORTCUTS.md`](docs/SHORTCUTS.md) — keyboard shortcuts reference
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — workspace architecture & crate map
- [`.github/CONTRIBUTING.md`](.github/CONTRIBUTING.md) & [`.github/SECURITY.md`](.github/SECURITY.md) — contributing & security policy

### Privacy

YAL has no accounts, no telemetry, and no analytics. Network calls happen only when you
explicitly use live currency exchange rates, open external URLs/Quicklinks, run Screen
Translate Lens, or download the optional PP-OCRv6 OCR model.
