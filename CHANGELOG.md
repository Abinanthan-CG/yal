# Changelog

All notable changes to YAL are recorded here.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and YAL uses [semantic versioning](https://semver.org/spec/v2.0.0.html).

**YAL** (*Yet Another Launcher*) is a fast, pure-Rust Win32 + Direct2D keyboard launcher for Windows.

---

## [1.3.0] - 2026-12-06

Major feature and native UI release for **YAL** — introducing a standalone two-pane Direct2D **Settings window**, a full native Direct2D/DirectWrite **design system overhaul** with 9 curated mood themes, a Google Lens-style **Screen Translate overlay**, and offline **PP-OCRv6 Small** pure-Rust neural OCR.

### Added
- **Standalone Two-Pane Native Settings Window (`Ctrl+,`):** Frameless `920 × 620` DIP pure-Rust Win32 + Direct2D + DirectWrite Settings window (destroyed completely on close for 0 MiB idle RAM) featuring 6 sidebar categories (`General`, `Hotkeys`, `Features`, `OCR & Color`, `Screen Translate`, `Data & About`), live global cross-category search (`Ctrl+F`), 3×3 miniature **Theme Preset** swatch cards, **Compact / Expanded** visual cards, segmented pills, toggle switches, interactive scrollbar, live generation-isolated global hotkey capture, inline Windows DPAPI-masked API key & OpenAI endpoint controls, and instant live theme synchronization with the palette.
- **Native Design System Overhaul & 9 Curated Mood Themes:** Dual-layer subtle gradient surfaces, `Segoe UI Variable Text`/`Display` + `Cascadia Mono` typography with automatic Windows 10 `FindFamilyName` fallback, tabular numerals (`tnum`/`zero`), `0.5px` HiDPI hairlines, double-bevel `344px` Action Panel with bottom filter, ambient floating HUD glow with `SHQueryUserNotificationState` fullscreen suppression, measured footer hit boxes, double-inset Emoji Grid ring, `Ctrl+Down`/`Ctrl+Up` section jumping, 9 contrast-calibrated mood theme presets (`Auto`, `Obsidian`, `Porcelain`, `Nordic`, `Ember`, `Midnight`, `Rose Mist`, `Glacier`, `Amber Dusk`), WCAG 2.1 `Color::contrast_adjust`, and 12-color theme URL parsing.
- **Google Lens-Style Screen Translate Overlay (`Ctrl+Alt+L`):** Full-screen interactive Direct2D overlay translating live screen text in place with inline target language cycling (`Tab`), instant copy, zero-setup free Google Translate, and optional Windows DPAPI-encrypted BYOK **DeepL** and **OpenAI-Compatible** endpoints.
- **Pure-Rust PP-OCRv6 Small Neural OCR (`--ocr-worker`):** Offline neural OCR powered by pure-Rust RTen inference inside an ephemeral worker process (50+ languages, 0 MiB idle overhead in the main tray app), with automatic Windows WinRT OCR fallback.
- **Direct Emoji Insertion & Clipboard Date Grouping:** Emojis now insert directly via Unicode `SendInput` without cluttering clipboard history, and Clipboard History groups entries cleanly by Today, Yesterday, and local calendar date.

### Fixed & Hardened
- **Reliable Popup Z-Order Promotion & Focus Handoff:** Added `HWND_TOPMOST` → `HWND_NOTOPMOST` Z-order promotion for `SettingsWindow` and `OnboardingWindow` so they always open cleanly above active desktop apps from the tray or hotkeys, and eliminated `Ctrl+,` activation-grace focus races with `PaletteReply::CloseNoRestore`.
- **UTF-8 BOM Resilience in `WindowsSettings`:** Stripped leading UTF-8 BOMs (`\u{feff}`) when reading `settings.json` so manual edits from Notepad or PowerShell always load cleanly.
- **WinRT OCR Capture Fidelity:** Avoided 2× upscaling on large WinRT desktop captures so monospace columns stay crisp and aligned.

---

## [1.2.0] - 2026-11-30

Major runtime efficiency, reliability, and architecture release for **YAL** — cutting idle tray RAM by **~84%** (~68 MiB → ~11 MiB private), halving idle threads & kernel handles, eliminating Direct2D brush & keystroke allocation overhead, removing legacy `chrono` dependencies, and modularizing the core UI and launcher codebase.

### Performance & Memory
- **Lazy Direct2D & Emoji Catalog Initialization:** Deferred Direct2D `Renderer` creation until first palette reveal (avoiding GPU/DXGI driver DLL initialization while idle in the tray) and switched `EmojiIndex` to lazy `OnceLock` loading on first Emoji Picker open.
- **Single-Thread IPC & File Watcher Multiplexing:** Consolidated `Local\YAL-quit`, `Local\YAL-show`, and `Local\YAL-onboarding` event listeners into a single `WaitForMultipleObjects` `InstanceSignals` thread, and rewrote `FileWatcher` to multiplex up to 63 overlapped `ReadDirectoryChangesW` roots with inline 500ms debouncing onto one OS thread (cutting idle threads from 35 → 15 and kernel handles from 900 → 505).
- **O(1) Direct2D Brush Reuse & Zero-Copy Rebuilds:** Replaced linear brush lookup caches in both the palette renderer and onboarding wizard with reusable `SetColor` solid brushes (`solid_brush` + `effect_brush`), unified bounded `IconCache` (256 entries), trimmed SQLite heap memory after incremental file walks (`PRAGMA shrink_memory;`), and removed redundant per-keystroke clones in `rebuild_current_model`.

### Fixed & Hardened
- **Synchronous Post-Resize DWM Repaint:** Fixed Compact → Expanded palette height transitions on Windows 11 DWM by invalidating and calling `UpdateWindow` immediately after `SetWindowPos` completes rather than validating prematurely inside `WM_SIZE`.
- **Deterministic Silent Upgrades (`--quit-running`):** `yal.exe --quit-running` now waits up to 3 seconds for the single-instance lock to clear before returning so NSIS silent upgrades never race a shutting-down instance.
- **Win32/GDI RAII Guards & Zero Ignored Advisories:** Added RAII drop guards for Win32 kernel handles (`OwnedHandle`, `SharedHandle`) and GDI resources (`OwnedDc`, `OwnedBitmap`, `SelectedGdiObject`, `OwnedFont`, `OwnedBrush`), migrated all remaining date/time code from `chrono` to `jiff`, removed `chrono` from the dependency graph (`cargo deny check` now passes with zero ignored advisories), and enabled workspace-wide Clippy performance lints (`perf`, `redundant_clone`, `needless_pass_by_value`, `inefficient_to_string`, `trivially_copy_pass_by_ref`).

### Architecture
- **Modularized Core Subsystems:** Split the three largest source files into focused, zero-cycle submodules with strict visibility and explicit imports: `crates/tc-ui/src/paint/` (6 modules), `crates/tc-ui/src/onboarding/` (6 modules), and `apps/yal/src/native/` (8 modules).

---

## [1.1.1] - 2026-11-29

Bug-fix & rendering polish release for **YAL** eliminating UI/toast flicker and fixing Emoji Picker arrow navigation while searching.

### Fixed
- **Emoji Picker `←` / `→` navigation while searching:** Plain Left and Right arrows now always navigate across the 2D Emoji Grid even while a search query is typed (matching Up/Down arrows), while `Shift+←/→` (text selection), `Ctrl+←/→` (word jump), `Home`/`End`, and `Alt+←` (back) keep native search-bar behavior. Keyboard grid movement also clears stale mouse hover so the footer updates immediately to the newly selected emoji.
- **Zero-flicker compact floating HUD toast:** Rebuilt the floating toast notification on an offscreen 32-bit premultiplied BGRA DIB painted once via Direct2D `ID2D1DCRenderTarget` (`D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE`) and presented atomically via `UpdateLayeredWindow` before showing, with GPU-composited fade-in/fade-out and single-active toast replacement so consecutive toasts never overlap or flicker. Compacted height from `44` → `32 DIP` with exact DirectWrite text-width sizing (`84–290 DIP`) inside a sleek rounded capsule with a soft drop shadow.
- **Zero-flicker main palette, capture overlays & onboarding:** Removed `CS_HREDRAW | CS_VREDRAW`, cached cue-banner placeholder, child `EDIT` rects, and D2D target pixel size to stop unconditional `SetWindowPos` / `EM_SETCUEBANNER` churn on every keystroke, painted synchronously inside `WM_SIZE` on visible height changes, eliminated double-repaints on selection changes, added `D2DERR_RECREATE_TARGET` recovery, and pre-rendered the first frame before `ShowWindow` across the palette, OCR/Color Picker overlay, and Onboarding Wizard.

---

## [1.1.0] - 2026-11-29

Feature release for **YAL** adding native **Screen OCR & QR decoding**, a native **Color Picker & Inspector**, a **Raycast-inspired First-Run Onboarding Wizard**, and upgraded **Clipboard History preview & multi-line editing**.

### Added
- **5-Step First-Run Onboarding Wizard (`--onboarding`, `Show Welcome Guide`):** Frameless `1040 × 640` DIP pure-Rust Direct2D welcome experience with a floating bottom glass navigation dock, monumental anodized hardware keycaps (`96×96` modifier + `360×96` Spacebar), single live Hotkey Recorder box with system-shortcut conflict protection, live Dark/Light & Compact/Expanded preview cards, a 2×3 Bento feature showcase with hand-drawn Direct2D mini UI vignettes and `Launch at Login` toggle, and a full-canvas Direct2D confetti burst that launches straight into YAL when you press your new shortcut. Auto-opens on fresh installs only and can be replayed anytime via **`Show Welcome Guide`** or `yal.exe --onboarding`.
- **Native WinRT Screen OCR & Pure-Rust QR Decoding (`Ctrl+Alt+T`):** Drag-to-select Direct2D capture overlay across multi-monitor DPI setups with zero external OCR binaries; supports **Smart** (paragraph reflow & URL cleanup) vs **Raw** (`Tab`) text modes, automatic 2×/3× small-crop upscaling + padding, `Shift`-held preview pane, pure-Rust QR code decoding (`rqrr`), and **Clipboard Image OCR** (`Ctrl+Shift+O`). Configurable **OCR Language** and **OCR Formatting Mode** under Settings.
- **Native Color Picker & Color History Inspector (`Ctrl+Alt+X`):** Real-time Direct2D pixel-magnifier loupe with zoom controls and arrow-key pixel nudging, instant copy in `HEX`, `RGB`, `HSL`, or `OKLCH` (configurable default format), persistent **Color History / Inspector** (`%APPDATA%\yal\color-history.json`) with WCAG `AA`/`AAA` contrast checks and a 9-step shade ramp.
- **Clipboard History Preview Selection & Multi-Line Editor:** Scroll and select preview text directly in the Direct2D Master-Detail pane (`Ctrl+C` or right-click for partial copy, preserving up to `32,000` characters), and edit text clips in place (`Ctrl+E`, save in place with `Ctrl+Enter`/`Ctrl+S`, or save as a new copy with `Ctrl+Shift+Enter`/`Ctrl+Shift+S`).

### Improved & Fixed
- **Clipboard Action Menu & UX:** Expanded `Ctrl+K` Action Menu automatically on short lists when Preview (`Ctrl+I`) is off, fixed Clipboard History first-press open and foreground focus preservation, switched destructive delete to `Ctrl+D`, and improved search ranking so `"clipboard history"` ranks **Clipboard History** #1.
- **Hardened Settings & Installer-Only Packaging:** Upgraded `WindowsSettings` to atomic temp-file replacement with automatic `.bak` recovery on interrupted writes, fixed NSIS upgrades to remove legacy stray `portable` markers, and streamlined releases to per-user **NSIS installers only** (`yal-setup-1.1.0-x64.exe` and `yal-setup-1.1.0-arm64.exe`).

---

## [1.0.1] - 2026-11-26

Polish & daily-driver bug-fix release for **YAL**.

### Fixed
- **No background CMD window:** Switched `yal.exe` to the native Windows GUI subsystem (`#![windows_subsystem = "windows"]`) with smart parent-console attachment for `--self-test`, `--version`, and `--help`, eliminating the background console window on launch.
- **Centered spawn & draggable window:** Palette now spawns dead-center on the active monitor, can be dragged freely by its header/footer/border chrome (remembering position across opens), double-clicks back to center, and resets cleanly to the default centered screen when dismissed with `Esc`.
- **Reliable click-outside dismiss:** Added an active-only low-level mouse hook (`WH_MOUSE_LL`, 0% idle overhead) and foreground-lock fallback so clicking anywhere outside YAL — Desktop, Taskbar, another monitor, or an elevated app — hides YAL immediately.
- **System tray focus & branding:** Fixed `Open YAL` and `Settings` from the system tray previously auto-dismissing into the background (`TPM_RETURNCMD` + activation grace window), and replaced remaining `"Tinycast"` UI strings (`Support YAL`, `YAL Settings`, `About YAL`, `Quit YAL`).
- **Hotkey recording UX:** Fixed highlight jumping back to row 0 when recording a shortcut in Settings, and added a coral-amber highlighted row ring, prompt, and `● Recording…` pill right on the active option.
- **Clipboard History thumbnails, icons & smart copy:** Added real center-cropped image thumbnails, Windows Shell file icons, real source-app logos, and Direct2D vector icons directly in the Clipboard History list; single-clicking a clip now selects and previews it without pasting; pressing `Enter` pastes when a valid target app is behind YAL or falls back to an active clipboard copy when on Desktop/Taskbar/no target.

### Added
- **Built-in global shortcuts for core actions:** Ready out of the box and rebindable/clearable under **Settings → Action Hotkeys** (`Ctrl+Alt+V` Clipboard History, `Ctrl+Alt+E` Emoji & Symbols, `Ctrl+Alt+S` Snippets, `Ctrl+Alt+F` Search Files, `Ctrl+Alt+W` Switch Windows, `Ctrl+Alt+N` Quick Notes, `Ctrl+Alt+Q` Quicklinks, `Ctrl+Alt+C` Calculator History, `Ctrl+Alt+P` Paste Next).
- **Scoop bucket & validated WinGet manifests:** Live Scoop bucket (`bucket/yal.json`) and schema-validated multi-file WinGet manifests (`1.12.0`).

---

## [1.0.0] - 2026-11-25

First official **1.0.0** release of **YAL** — a pure-Rust, Win32 + Direct2D + DirectWrite
keyboard launcher for Windows 10 and 11 with zero WebView2, Electron, or Node dependencies.

### Highlights
- **Pure Win32 + Direct2D + DirectWrite UI (`tc-ui`)**: Hardware-accelerated palette with native Windows 11 rounded corners and DWM border framing, Compact (single search bar pill) & Expanded window modes, automatic Dark & Light neutral themes, real Windows app icons, Master-Detail split preview panes (`Ctrl+I`), floating `Ctrl+K` Action Panel, Direct2D HUD toasts, and YAL's original **Launch Ring** SVG vector identity (`assets/yal.svg`, `assets/yal-mark.svg`, multi-resolution `assets/yal.ico`).
- **App, MSIX & Command Search (`tc-apps`, `tc-search`, `tc-commands`)**: Start Menu, App Paths, Uninstall registry, and WinRT Microsoft Store / MSIX app discovery; frecency ranking; favorites (`Ctrl+1..0`); always-on `Use "<query>" with...` fallback search commands; custom shell commands inside Win32 Job Objects; and Raycast script-command import.
- **SQLite WAL + FTS5 File Search (`tc-files`)**: Background indexing of non-hidden user folders with FTS5 trigram matching, path-component ranking, live overlapped Win32 `FileWatcher`, type filters, `Tab` folder drill-down, Reveal in Explorer, and Recycle Bin actions.
- **Swiss-Army Calculator (`tc-calc`)**: Arithmetic, unit & compound-unit math, live FX (159 fiat + 23 crypto), DST-aware timezones, wall-clock date/time countdowns (`hours till 27 nov`, `days between ...`), variables & `ans`, color transforms, statistics, finance, chemistry, and Calculator History.
- **Clipboard History, Snippets, Emoji & Window Management (`tc-clipboard`, `tc-snippets`, `tc-emoji`, `tc-windows`, `tc-platform-win`)**: Rich text/image/file clipboard history with `Paste Queue`, Markdown snippets with live `!keyword` auto-expansion and Raycast import, 2D DirectWrite color emoji grid, 40 window tiling/moving commands + Window Switcher, Quicklinks with inline `Tab` arguments, Quick Notes, per-command hotkeys & aliases, `CapsLock` Hyperkey, 64 Settings, and SHA-256 verified Backup & Restore (`tc-backup`).

### Earlier Development Notes (Pre-1.0 Port History)

### Added
- **The arithmetic that carries a unit**: a value now carries its measurement, so `10kg + 500g` answers
  `10,500 g`, `5 feet 3 inches` answers `5.25 ft`, `5m * 4m` answers `20 m²`, `60 mph * 2.5 hours` answers
  `150 mi`, and `10kg + 500g to lb` answers `23.14853753 lb`. The measurement lives in
  `tc-calc::measure`; the parser carries it through the calculation.
- **The functions of a measurement**: the lists of measures are reduced in the unit of the first one, so
  `min(1km,999m)` answers `0.999 km` and `sum of 1 km and 500 m` answers `1.5 km`.
- **The compound a unit makes with another unit name**: `60 miles per hour` answers `60 mi/hr`,
  `10 kg/m3` answers `10 kg/m³`, and `50 usd per hour` answers `50 USD/hr`.
- **The palette's screen system** in `tc-palette`: the screens and how they stack, the keys and
  the translation from upstream's Mac chords to Windows, the escape chain, the tab cycle, the
  emacs chords, the slim bar of the compact mode, and the actions menu. The window no longer
  decides what a key means - it asks, and is told.
- **The file-search screen**: Recent with nothing typed, Results with something typed, the
  seven kinds of the filter applied during the search so it never hides a match the result limit
  had already cut off, and the files below the launcher's own rows.
- **The file row's actions**: Open File / Open Folder, Show in File Explorer, Filter by Type,
  Copy Name, Copy Path and Move to the Recycle Bin - the last one through `SHFileOperationW`
  with `FOF_ALLOWUNDO`, so the file can be put back.
- **The General pane** of the settings screen: the appearance, the animations, the interface
  size, the window mode, the escape behaviour and the pop-to-root delay, each one changeable
  and written down.
- **The launcher's own manifest**, in `apps/yal/windows/yal.manifest`: `asInvoker`,
  `PerMonitorV2,PerMonitor`, `longPathAware` and UTF-8 as the active code page, embedded
  through `tauri-build`.

- **The command catalogue** in `tc-commands`: every built-in command, the Settings pane it belongs
  to, the switches that decide which of them exist, and what a second press of the shortcut does -
  most commands that open a screen toggle, Switch Windows cycles.
- **The custom commands**: upstream's fields, defaults and validation, kept in
  `%APPDATA%\yal\commands.json`. Only the name is searchable, a cleared Enabled checkbox keeps
  the command and its shortcut but stops it running, and a command can be taken out of the main
  search without losing its shortcut.
- **The shell runner**: a real Windows runner for a command that names its shell - PowerShell,
  cmd, Git Bash or WSL. The command runs with no console window, its input is closed, the
  environment is inherited plus `TINYCAST=1`, it starts in its Run In folder, there is no
  timeout, and the command and everything it started sit in a job object, so `Stop` ends the whole
  tree while quitting the app leaves the command running. The values are passed positionally and
  never spliced into the command text.
- **The Raycast script-command import**: a folder of Raycast scripts becomes custom commands, with
  the same `@raycast.*` fields and the shebang's interpreter resolved against Windows.
- **The palette's values and confirmation**: a command that asks for values shows the fields
  beside the search field, and a command that needs confirmation asks first, in plain words, with
  the command's name and full text.

- **The calculator's percentage phrasings** in `tc-calc`: upstream's table of shapes, in upstream's
  order — a word between the percentage and of/on/off only names it (`20% discount off 100` is
  `20% off 100`), a tip is the tip on its own, a tax already inside a price is inside it
  (`20% vat in 120` is `20`), the shares, the changes, the rule of three in both its orders and
  the ratios — and the card says what it answered: `Tip`, `Discounted`, `Increased`, `Total`,
  `Tax`, `Percentage`, `Percent Change`, `Proportion`, `Ratio`.
- **The calculator's money**: upstream's currency table — 159 fiat currencies and 23 coins, the
  nouns that name one, the contested ones written by hand, and the codes people spell from the
  sign — transcribed from upstream's generated data by `scripts/gen-currency-table.ps1`. A value
  carries its currency through the calculation, so `20% discount off $100` is `80.00 USD`.
- **The calculator's reductions over a spoken list**: upstream's `CalcStatistics` — the phrase is
  lowered to the function call it names, so `median of 3, 1, 2` is `2` with the badge `Median`,
  `count of 4, 8, 15, 16, 23, 42` is `6`, and `standard deviation of 2, 4, 4, 4, 5, 5, 7, 9` is
  `2.138089935`.
- **The calculator's math asked in words**: upstream's `CalcSpokenMath` — `is 97 prime` is `true`,
  `remainder of 20 divided by 3` is `2`, `clamp 20 between 5 and 15` is `15`, `5 choose 3` is
  `10`, `5 permutation 3` is `60`, `logarithm 81 base 3` is `4`, `5 root of 32` is `2` and
  `5 as multiplier of 1` is `5x`.
- **The calculator's shared amounts**: `85 + 20% split 3` is `34`, `$120 split 4` is `30.00 USD`,
  and the card says `Per Person`.
- **The calculator's money over time**: the compound growth, loans and returns of upstream's
  `CalcFinance` — the future value, the interest, the present value, the monthly, annual and
  total payments, the interest a loan earns, the return on an investment, its yearly return and
  the capital an investment needs — and upstream's `CalcGrowth`, the phrases about a steady rate:
  `20 after 5 years at 5% every year` is `25.52563125` and `time from 20 to 30 at 5% every year`
  is `8.310386223 yr`.
- **The snippet record and its Markdown file** in `tc-snippets`: the front matter, the body kept
  exactly as written, the files that are rejected and why, and the small locale table the date
  tokens format with.
- **The snippet template engine**: every placeholder (`{clipboard}`, `{selection}`, `{date}`,
  `{time}`, `{datetime}`, `{day}`, `{uuid}`, `{cursor}`, `{argument name="…"}`,
  `{snippet:Name}`), the offsets, the formats, the locales and the modifiers — and a token that
  cannot be read stays in the text as it was written.
- **The system actions, working on Windows**: twenty of the thirty-two now run for real — the
  session actions, the media and volume keys, Show Desktop, the light and dark theme, hiding and
  showing the windows, quitting them, and the Recycle Bin — and they are rows in the palette
  under their own section. The twelve Windows has no answer for say so instead of doing
  something else, and the five that upstream asks about still ask first.
- **The favorites slots**: the number keys that open a favorite, with the tenth on the digit `0`,
  addressed by the ANSI number row so the layout does not matter.
- **The fallbacks**: the four built-in fallbacks, a quicklink fallback, the stored order and the
  section header that elides a long query in the middle.
- **The calculator's arithmetic core** in `tc-calc`, ported from upstream's calculator model:
  the tokenizer, the expression parser, the evaluation engine, the math functions, the
  rounding and the number formatting, with upstream's own `calc-test.swift` as the oracle
  and 66 tests. The engine asks a catalog about the units and the currencies it meets and
  answers `Unsupported` for a query it cannot finish, so the unit catalog can be added
  without touching the engine.
- **The snippet library** in `tc-snippets`: the repository that reads and writes the
  Markdown files, the store that holds them, the keyword policy that pastes a snippet
  by typing `!keyword` (the longest match wins), and the Raycast import, with 15 tests
  written from upstream's own expectations. Creating a snippet now writes a new file
  instead of overwriting one that was already there.
- **The clipboard model** in `tc-clipboard`: what an entry is, how its text is
  classified as plain text, a link, an e-mail address or a colour, how a colour
  is written in every notation and parsed back, the filters, the capture policy, the
  paste sequence that tells one gesture from three, and the store with its pins and
  its resident window. 94 tests, all of them passing.
- **The whole unit table** in `tc-calc`, with the conversions between two units
  and the answers told in two units of one kind: `10 km to m` is `10,000 m`,
  `250 sq ft to m2` is `23.22576 m²`, and `1.75 m to feet and inches` is
  `5 ft 8.897637795 in`. The calculator's answer is a row in the palette now, and
  opening the row copies the answer.
- **The emoji model** in `tc-emoji`: the whole catalog of 2 136 emoji and symbols,
  upstream's search with upstream's ranking, the pins, the frequency, the skin
  tones and the grid's navigation, with 32 tests written from upstream's own test
  files. The picker screen is not built yet.
- **The search slice** in `tc-search`, ported from upstream's launcher model:
  the fold and the tiered match, the scorer where a word start outscores any
  the fold and the tiered match, the scorer where a word start outscores any
  other letter, the relevance cells that weigh a name against the thing that
  provides it, the learned ranking that remembers what the user opens, the
  Latin spellings for names in other scripts, the rules that decide which
  names an entry is found by, and the ordering that decides which entry comes
  first.
- **Upstream's own tests as the oracle.** All 19 pinned matcher scores, the
  sensitivity levels, the transliterations, the 25 comparator rules and the
  12 category rules, plus the frecency curve and the learned-term rules, are
  tests in this repository with upstream's own numbers.
- **A second ledger file.** `parity/status.toml` holds the port's verdict on
  each generated row, with the evidence that shows it, so regenerating the
  ledger's scope from upstream's documentation never loses it.
- **The quicklink destination rules** in `tc-core`: what a saved link points
  at is worked out from its shape alone — a path, a web page, a share, a link
  into another application, or a bare domain written down from memory. The
  `url` crate's own conversion is per-platform, so a `file:` URL is read here
  instead: a host is a UNC share, and a leading `/C:` is a drive.

### Changed

- The parity ledger's evidence may now name the module a test lives in, as
  `crate::module::test_name`.
- Every open parity row now carries a reason that names the piece that is
  missing, from `parity/reasons.toml`, one line per page.
- `BUILD_WITH_AI.md` describes the ledger's two files and the new frontend
  build step, and `scripts/check-build-with-ai.ps1` runs every command it
  lists. CI runs it too.

### Fixed

- The launcher did not carry the manifest `docs/WINDOWS-MAPPING.md` claimed it
  did: no `requestedExecutionLevel`, no `dpiAwareness` and no `longPathAware`.
  It carries all three now, and the whole document was read back out of the
  rebuilt binary.

- The repository had no frontend source: the palette was a hand-written page
  in a directory that is not committed, so a fresh clone could not build the
  application. The interface is now Solid and TypeScript in `frontend/src/`,
  built by Vite.

## [0.1.0] — 2026-11-10

The first release. It is the foundation of the port: the shell, the platform
layer, the domain model, the build and the ledger. Most features are not
ported yet, and `PARITY.md` says so for each one.

### Added
- **The command catalogue** in 	c-commands: every built-in command, the Settings pane it belongs
  to, the switches that decide which of them exist, and what a second press of the shortcut does â€"
  most commands that open a screen toggle, Switch Windows cycles.
- **The custom commands**: upstream's fields, defaults and validation, kept in
  `%APPDATA%\yal\commands.json`. Only the name is searchable, a cleared Enabled checkbox keeps
  the command and its shortcut but stops it running, and a command can be taken out of the main
  search without losing its shortcut.
- **The shell runner**: a real Windows runner for a command that names its shell â€" PowerShell,
  cmd, Git Bash or WSL. The command runs with no console window, its input is closed, the
  environment is inherited plus `TINYCAST=1`, it starts in its Run In folder, there is no
  timeout, and the command and everything it started sit in a job object, so `Stop` ends the whole
  tree while quitting the app leaves the command running. The values are passed positionally and
  never spliced into the command text.
- **The Raycast script-command import**: a folder of Raycast scripts becomes custom commands, with
  the same `@raycast.*` fields and the shebang's interpreter resolved against Windows.
- **The palette's values and confirmation**: a command that asks for values shows the fields
  beside the search field, and a command that needs confirmation asks first, in plain words, with
  the command's name and full text.

- **The palette shell.** A borderless, always-on-top WebView2 window that
  appears on the global hotkey and hides again when it loses focus.
- **The system tray.** Six items: Open YAL, Settings, Check for Updates,
  About YAL, Support Tinycast, and Quit YAL.
- **The single-instance lock.** A named mutex, `Local\YAL-single-instance`.
  A second launch hands its arguments to the running instance instead of
  starting another one.
- **The quit signal.** A named event, `Local\YAL-quit`, so the installer can
  close a running instance before it replaces the program files.
- **The `tinycast://` protocol**, registered per user under
  `HKCU\Software\Classes`.
- **The domain model** in `tc-core`: all 46 built-in commands with their exact
  upstream identifiers, all 32 system actions with their categories and
  confirmations, the launcher-row identifier scheme, the deeplink grammar, and
  the strict UUID rules. 50 tests.
- **The platform layer**: `tc-platform` holds the traits and their in-memory
  fakes, `tc-platform-win` holds the Win32 implementation — paths, the
  clipboard, the foreground window, the window list, the integrity level, the
  keyboard hook and the single-instance lock. 6 tests, all on real Windows.
- **Three helper processes**: the file indexer, the text recognition helper
  and the dictation helper. Each runs in its own process so that a large
  scan, a large document or a large model cannot block the palette.
- **The self-test.** `yal.exe --self-test` checks twelve subsystems on the
  machine it runs on and prints the result as JSON. It is how the CI job
  proves the build works on real Windows.
- **The parity ledger.** 2 309 rows across all 42 upstream documentation
  pages, generated rather than hand-written, validated on every build, and
  rendered into [`PARITY.md`](PARITY.md).
- **The build tool** `xtask`: `parity`, `ledger`, `tags`, `i18n`, `dist` and
  `selftest`.
- **The installer.** A per-user NSIS installer with optional Start menu,
  desktop and login-item sections. It never asks for administrator rights,
  and it leaves your data alone when it is uninstalled unless you ask it not
  to.
- **The portable build**, with its data in a folder next to the executable.
- **The checksums.** `SHA256SUMS.txt` for every artifact.
- **The CI workflows.** A fast pure-logic job on Ubuntu, a full Windows job
  on `windows-latest`, and a release workflow that builds both architectures
  from a tag.
- **The documentation**: this file, [`README.md`](README.md),
  [`BUILD.md`](BUILD.md), [`BUILD_WITH_AI.md`](BUILD_WITH_AI.md),
  [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md),
  [`docs/WINDOWS-MAPPING.md`](docs/WINDOWS-MAPPING.md),
  [`docs/SHORTCUTS.md`](docs/SHORTCUTS.md), and the decision and port-note
  logs.

### Not included yet

Most of the product. `PARITY.md` lists every feature and sub-feature with its
status and, where it is not ported, the reason. At this release every row is
`NOT PORTED` except the ones the domain-model tests prove.

### Licence

AGPL-3.0-only, as a derivative work of Tinycast. See
[`LICENSE`](LICENSE), [`NOTICE.md`](NOTICE.md) and
[`UPSTREAM.md`](UPSTREAM.md).

[Unreleased]: https://github.com/Abinanthan-CG/yal/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/Abinanthan-CG/yal/releases/tag/v0.1.0
