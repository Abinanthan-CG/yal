//! Release microbenchmarks for YAL's 10 primary interactive hot paths.
//!
//! Run with:
//! `cargo test --release -p yal perf_bench::run_hotpath_benchmarks -- --ignored --nocapture`
//! Set `YAL_BENCH_OUT=<path>` to emit structured JSON results.

use std::collections::{BTreeMap, BTreeSet};
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use jiff::tz::{Offset as TzOffset, TimeZone};
use serde::Serialize;
use tc_apps::{Program, Source as ProgramSource};
use tc_calc::{evaluate_with_context, CalcContext, CalcOutcome, FullCatalog};
use tc_clipboard::{ClipboardFilter, ClipboardItem, ClipboardRetention, ClipboardStore, ItemKind};
use tc_commands::model::CustomCommand;
use tc_emoji::{EmojiIndex, FrequentEmojiStore};
use tc_files::index::{Backing, Entry as FileEntry};
use tc_files::store::IndexStore;
use tc_search::entry_naming::{EntryNaming, Sources};
use tc_search::matcher::{SearchSensitivity, SearchText};
use tc_search::order::{Entry as SearchEntry, LauncherOrder, Query as LauncherQuery, Signals};
use tc_search::ranking::LauncherUsage;
use tc_snippets::template::{ExpansionContext, SnippetTemplateEngine, ValueEncoding};
use tc_snippets::{Snippet, StoredSnippet};
use tc_ui::settings_window::{
    ActionHotkeyEntry, SettingsCategory, SettingsSnapshot, SettingsViewState,
};
use tc_ui::Color;

use crate::features::ClipboardViewFilter;
use crate::launcher::LauncherState;
use crate::screens::clipboard_model;

const MEASURED_BATCHES: usize = 7;
const TARGET_BATCH_SECS: f64 = 0.020;
const MIN_BATCH_SECS: f64 = 0.010;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Serialize)]
struct BenchReport {
    profile: &'static str,
    batches: usize,
    benchmarks: Vec<BenchResult>,
}

#[derive(Debug, Serialize)]
struct BenchResult {
    name: &'static str,
    unit: &'static str,
    ops_per_batch: u64,
    median_us: f64,
    min_us: f64,
    max_us: f64,
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("yal_perf_{prefix}_{pid}_{seq}_{nanos}"));
        std::fs::create_dir_all(&path).expect("create benchmark temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Measure `op` using warmup + calibration so every measured batch runs >= 10ms.
/// Each invocation of `op` executes `ops_per_call` logical operations.
fn bench_hotpath<F: FnMut()>(
    name: &'static str,
    unit: &'static str,
    ops_per_call: u64,
    mut op: F,
) -> BenchResult {
    let mut calls_per_batch: u64 = 1;
    loop {
        let t0 = Instant::now();
        for _ in 0..calls_per_batch {
            op();
        }
        let dt = t0.elapsed();
        if dt.as_secs_f64() >= TARGET_BATCH_SECS {
            break;
        }
        let nanos = dt.as_nanos();
        if nanos == 0 {
            calls_per_batch = calls_per_batch.saturating_mul(16);
        } else {
            let target_ns = TARGET_BATCH_SECS * 1_000_000_000.0;
            let scale = (target_ns / nanos as f64).ceil().clamp(2.0, 16.0) as u64;
            calls_per_batch = calls_per_batch.saturating_mul(scale);
        }
        if calls_per_batch >= 500_000 {
            break;
        }
    }

    // Extra warmup batch at calibrated size.
    for _ in 0..calls_per_batch {
        op();
    }

    // Ensure batch duration comfortably exceeds MIN_BATCH_SECS.
    let probe = Instant::now();
    for _ in 0..calls_per_batch {
        op();
    }
    let probe_secs = probe.elapsed().as_secs_f64();
    if probe_secs < MIN_BATCH_SECS && probe_secs > 0.0 {
        let bump = ((TARGET_BATCH_SECS / probe_secs).ceil() as u64).max(2);
        calls_per_batch = calls_per_batch.saturating_mul(bump);
    }

    let total_ops = calls_per_batch.saturating_mul(ops_per_call);
    let mut samples_us = [0.0_f64; MEASURED_BATCHES];
    for sample in &mut samples_us {
        let t0 = Instant::now();
        for _ in 0..calls_per_batch {
            op();
        }
        let elapsed = t0.elapsed();
        *sample = (elapsed.as_secs_f64() * 1_000_000.0) / (total_ops as f64);
    }
    samples_us.sort_by(f64::total_cmp);

    BenchResult {
        name,
        unit,
        ops_per_batch: total_ops,
        median_us: samples_us[MEASURED_BATCHES / 2],
        min_us: samples_us[0],
        max_us: samples_us[MEASURED_BATCHES - 1],
    }
}

fn fixed_timestamp() -> jiff::Timestamp {
    jiff::civil::date(2026, 7, 24)
        .at(13, 5, 0, 0)
        .to_zoned(TimeZone::UTC)
        .expect("valid fixed timestamp")
        .timestamp()
}

fn bench_calc_miss_path() -> BenchResult {
    let catalog = FullCatalog;
    let ctx = CalcContext::fixed(fixed_timestamp(), TimeZone::UTC).with_last_answer(Some(42.0));
    let queries = [
        "chrome",
        "visual studio code",
        "settings",
        "clipboard history",
        "downloads",
        "spotify",
        "windows terminal",
        "notepad",
    ];
    for q in queries {
        let out = evaluate_with_context(q, &catalog, &ctx);
        assert!(
            matches!(out, CalcOutcome::NoCard),
            "expected NoCard for non-math query `{q}`, got {out:?}"
        );
    }
    bench_hotpath("calc_miss_path", "us/query", queries.len() as u64, || {
        for q in queries {
            let out = evaluate_with_context(black_box(q), &catalog, &ctx);
            black_box(out);
        }
    })
}

fn bench_calc_hit_path() -> BenchResult {
    let catalog = FullCatalog;
    let ctx = CalcContext::fixed(fixed_timestamp(), TimeZone::UTC).with_last_answer(Some(42.0));
    let queries = [
        "2 + 2 * 10",
        "100 usd in eur",
        "42 km to miles",
        "hours till 27 nov",
        "#ff6363 as oklch",
        "15% of 2400",
    ];
    for q in queries {
        let out = evaluate_with_context(q, &catalog, &ctx);
        assert!(
            matches!(out, CalcOutcome::Card(_)),
            "expected Card for calc query `{q}`, got {out:?}"
        );
    }
    bench_hotpath("calc_hit_path", "us/query", queries.len() as u64, || {
        for q in queries {
            let out = evaluate_with_context(black_box(q), &catalog, &ctx);
            black_box(out);
        }
    })
}

struct CoreSearchSpec {
    name: &'static str,
    alternates: &'static [&'static str],
    subtitle: Option<&'static str>,
    keywords: &'static [&'static str],
    alias: Option<&'static str>,
}

fn build_synthetic_search_entries(count: usize) -> Vec<SearchEntry> {
    let core_specs: &[CoreSearchSpec] = &[
        CoreSearchSpec {
            name: "Google Chrome",
            alternates: &["Chrome", "chrome.exe"],
            subtitle: Some("Google LLC"),
            keywords: &["browser", "web", "internet"],
            alias: Some("chr"),
        },
        CoreSearchSpec {
            name: "Visual Studio Code",
            alternates: &["VS Code", "Code.exe"],
            subtitle: Some("Microsoft Corporation"),
            keywords: &["editor", "ide", "code", "vsc"],
            alias: Some("vsc"),
        },
        CoreSearchSpec {
            name: "Windows Terminal",
            alternates: &["wt.exe", "Terminal"],
            subtitle: Some("Microsoft Corporation"),
            keywords: &["shell", "powershell", "cmd", "console"],
            alias: Some("wt"),
        },
        CoreSearchSpec {
            name: "System Settings",
            alternates: &["Settings", "ms-settings"],
            subtitle: Some("Windows"),
            keywords: &["preferences", "config", "control panel"],
            alias: Some("set"),
        },
        CoreSearchSpec {
            name: "Clipboard History",
            alternates: &["Clipboard"],
            subtitle: Some("YAL Built-in"),
            keywords: &["copy", "paste", "clips", "history"],
            alias: Some("clip"),
        },
        CoreSearchSpec {
            name: "Calculator",
            alternates: &["Calc", "calc.exe"],
            subtitle: Some("Microsoft Corporation"),
            keywords: &["math", "numbers", "convert"],
            alias: Some("calc"),
        },
    ];
    let prefixes = [
        "Studio", "Cloud", "Pro", "Dev", "Quick", "Smart", "Hyper", "Ultra", "Core", "Open",
    ];
    let domains = [
        "Notes", "Mail", "Music", "Photo", "Video", "Sync", "Drive", "Chat", "Docs", "Monitor",
        "Reader", "Writer", "Player", "Viewer", "Manager", "Builder", "Scanner", "Backup",
        "Archive", "Client",
    ];
    let publishers = [
        "Microsoft Corporation",
        "Google LLC",
        "Mozilla Foundation",
        "JetBrains s.r.o.",
        "Adobe Inc.",
        "Open Source Collective",
    ];

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let (name, alts, subtitle, keywords, alias, frecency, terms) = if i < core_specs.len() {
            let spec = &core_specs[i];
            (
                spec.name.to_string(),
                spec.alternates
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect::<Vec<_>>(),
                spec.subtitle.map(str::to_string),
                spec.keywords
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect::<Vec<_>>(),
                spec.alias.map(|a| SearchText::new(a, false)),
                180.0 - (i as f64) * 15.0,
                vec![spec.alias.unwrap_or("app").to_string()],
            )
        } else {
            let p = prefixes[i % prefixes.len()];
            let d = domains[(i / prefixes.len()) % domains.len()];
            let pub_name = publishers[i % publishers.len()];
            let name = format!("{p} {d} {i}");
            let alts = vec![format!("{p}{d}.exe"), format!("{d} Tool {i}")];
            let kws = vec![
                d.to_ascii_lowercase(),
                p.to_ascii_lowercase(),
                "utility".to_string(),
                "desktop".to_string(),
            ];
            let frecency = if i % 17 == 0 {
                45.0 + (i % 50) as f64
            } else {
                1.0
            };
            let terms = if i % 23 == 0 {
                vec![d.to_ascii_lowercase()]
            } else {
                Vec::new()
            };
            (
                name,
                alts,
                Some(pub_name.to_string()),
                kws,
                None,
                frecency,
                terms,
            )
        };

        let mut sources = Sources::new(&name)
            .with_alternate_titles(alts)
            .with_keywords(keywords);
        if let Some(sub) = subtitle {
            sources = sources.with_subtitle(sub);
        }
        let profile = EntryNaming::profile(&sources);
        let mut boosted_terms = BTreeSet::new();
        if i < core_specs.len() {
            if let Some(t) = terms.first() {
                boosted_terms.insert(t.clone());
            }
        }
        let signals = Signals {
            alias,
            usage: LauncherUsage {
                frecency,
                search_terms: terms,
            },
            priority: if i < core_specs.len() { 4 } else { 2 },
            title: name,
            boosted_terms,
        };
        out.push(SearchEntry::new(profile, signals));
    }
    out
}

fn bench_search_rank_1000() -> BenchResult {
    let entries = build_synthetic_search_entries(1_000);
    let queries = ["chr", "vsc", "term", "set", "clip", "calc"];
    for q in queries {
        let ranked = LauncherOrder::ranked(
            &entries,
            &LauncherQuery::new(q),
            SearchSensitivity::Medium,
            50,
        );
        assert!(!ranked.is_empty(), "expected matches for query `{q}`");
    }
    bench_hotpath("search_rank_1000", "us/query", queries.len() as u64, || {
        for q in queries {
            let query = LauncherQuery::new(black_box(q));
            let ranked = LauncherOrder::ranked(&entries, &query, SearchSensitivity::Medium, 50);
            black_box(ranked);
        }
    })
}

fn build_realistic_programs(count: usize) -> Vec<Program> {
    let core: &[(&str, &[&str], &[&str], &str)] = &[
        (
            "Google Chrome",
            &["Chrome", "chrome.exe"],
            &["browser", "web"],
            "Google LLC",
        ),
        (
            "Visual Studio Code",
            &["VS Code", "Code.exe"],
            &["editor", "ide", "vsc"],
            "Microsoft Corporation",
        ),
        (
            "Windows Terminal",
            &["Terminal", "wt.exe"],
            &["shell", "powershell", "cmd"],
            "Microsoft Corporation",
        ),
        (
            "Spotify",
            &["spotify.exe"],
            &["music", "audio", "player"],
            "Spotify AB",
        ),
        (
            "Notepad",
            &["notepad.exe"],
            &["text", "editor"],
            "Microsoft Corporation",
        ),
        (
            "Slack",
            &["slack.exe"],
            &["chat", "messaging"],
            "Salesforce",
        ),
        (
            "Discord",
            &["discord.exe"],
            &["chat", "voice"],
            "Discord Inc.",
        ),
        (
            "Firefox",
            &["firefox.exe"],
            &["browser", "mozilla"],
            "Mozilla Corporation",
        ),
    ];
    let adjectives = [
        "Apex", "Cloud", "Core", "Craft", "Fast", "Flex", "Hyper", "Meta", "Nova", "Open",
    ];
    let nouns = [
        "Studio", "Notes", "Reader", "Player", "Viewer", "Sync", "Vault", "Coder", "Track",
        "Mixer", "Desk", "Mail", "Draw", "Chart", "Build", "Shell", "Files", "Drive", "Scope",
        "Lens",
    ];
    let sources = [
        ProgramSource::StartMenu,
        ProgramSource::Store,
        ProgramSource::Registry,
        ProgramSource::AppPath,
    ];

    let mut programs = Vec::with_capacity(count);
    for i in 0..count {
        if i < core.len() {
            let (name, alts, kws, pub_name) = core[i];
            let p = Program::new(
                name,
                format!("C:\\Program Files\\{name}\\{name}.exe"),
                ProgramSource::StartMenu,
            )
            .with_alternates(alts.iter().map(|s| (*s).to_string()).collect())
            .with_keywords(kws.iter().map(|s| (*s).to_string()).collect())
            .with_publisher(Some(pub_name.to_string()));
            programs.push(p);
        } else {
            let adj = adjectives[i % adjectives.len()];
            let noun = nouns[(i / adjectives.len()) % nouns.len()];
            let name = format!("{adj} {noun} {i}");
            let p = Program::new(
                name.as_str(),
                format!("C:\\Program Files\\{adj}{noun}\\{adj}{noun}{i}.exe"),
                sources[i % sources.len()],
            )
            .with_alternates(vec![format!("{adj}{noun}.exe")])
            .with_keywords(vec![noun.to_ascii_lowercase(), "app".to_string()])
            .with_publisher(Some(format!("{adj} Software Inc.")));
            programs.push(p);
        }
    }
    programs
}

fn bench_launcher_keystroke_full() -> BenchResult {
    let tmp = TempDirGuard::new("launcher");
    let ranking_file = tmp.path().join("launcher-ranking.json");
    let programs = build_realistic_programs(400);
    let chrome_id = programs[0].id.clone();
    let vscode_id = programs[1].id.clone();
    let mut launcher = LauncherState::from_programs(programs, ranking_file);
    launcher.set_show_window_commands(true);
    launcher.set_last_calc_answer(Some(42.0));
    let custom_cmds: Vec<CustomCommand> = (0..15)
        .map(|i| {
            CustomCommand::new(
                format!("Deploy Service {i}"),
                format!("pwsh -Command echo deploy-{i}"),
            )
        })
        .collect();
    launcher.set_custom_commands(custom_cmds);
    launcher.remember(&chrome_id, "chr");
    launcher.remember(&vscode_id, "vsc");

    let queries = ["c", "ch", "chr", "chrome", "vsc", "half"];
    for q in queries {
        let rows = launcher.search(q);
        assert!(!rows.is_empty(), "expected launcher results for `{q}`");
    }
    bench_hotpath(
        "launcher_keystroke_full",
        "us/query",
        queries.len() as u64,
        || {
            for q in queries {
                let rows = launcher.search(black_box(q));
                black_box(rows);
            }
        },
    )
}

fn build_synthetic_clipboard_items(count: usize, pinned_count: usize) -> Vec<ClipboardItem> {
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let day_ms: i64 = 86_400_000;
    let sources = [
        "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
        "C:\\Users\\dabin\\AppData\\Local\\Programs\\Microsoft VS Code\\Code.exe",
        "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        "C:\\Windows\\explorer.exe",
    ];
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        let created_at = if i < count / 4 {
            now_ms - (i as i64) * 30_000
        } else if i < count / 2 {
            now_ms - day_ms - ((i - count / 4) as i64) * 45_000
        } else {
            let days_ago = 2 + ((i - count / 2) as i64 % 60);
            now_ms - days_ago * day_ms - (i as i64 % 3600) * 1_000
        };
        let pinned_at = if i < pinned_count {
            Some(now_ms - (pinned_count - i) as i64 * 1_000)
        } else {
            None
        };
        let src = Some(sources[i % sources.len()].to_string());
        let id = format!("00000000-0000-4000-8000-{i:012x}");
        let (kind, text) = match i % 6 {
            0 => (
                ItemKind::Text,
                format!("https://github.com/yal-org/repo-{i}/pull/{}?tab=files", i + 10),
            ),
            1 => (
                ItemKind::Text,
                format!(
                    "pub fn handle_request_{i}(input: &str) -> Result<String, Error> {{\n    Ok(input.trim().to_string())\n}}"
                ),
            ),
            2 => (
                ItemKind::Text,
                format!(
                    "Invoice #{:05} for Q{} consulting services — total $1,{:03}.00 due in 14 days.",
                    10_000 + i,
                    (i % 4) + 1,
                    100 + (i % 900)
                ),
            ),
            3 => (
                ItemKind::Text,
                format!("https://docs.example.com/api/v2/items/{i}?filter=active"),
            ),
            4 => (
                ItemKind::Text,
                if i % 12 == 4 {
                    let c = i / 12;
                    format!(
                        "#{:02x}{:02x}{:02x}",
                        (c * 37 + 20) % 256,
                        (c * 73 + 40) % 256,
                        (c * 109 + 60) % 256
                    )
                } else {
                    format!("Meeting notes #{i}: verify function latency and github CI pipeline")
                },
            ),
            _ => (
                ItemKind::File,
                format!("C:\\Users\\dabin\\Documents\\Invoices\\invoice_{i:04}.pdf"),
            ),
        };
        items.push(ClipboardItem {
            id,
            kind,
            text: Some(text),
            image_path: None,
            created_at,
            source_bundle_id: src,
            pinned_at,
        });
    }
    items
}

fn bench_clipboard_search_2000() -> BenchResult {
    let tmp = TempDirGuard::new("clipboard");
    let mut store = ClipboardStore::open(tmp.path()).expect("open clipboard store");
    store.set_retention(ClipboardRetention::Forever);
    let items = build_synthetic_clipboard_items(2_000, 50);
    let inserted = store
        .import_entries(&items)
        .expect("import clipboard items");
    assert_eq!(
        inserted, 2_000,
        "expected 2000 unique clipboard entries, got {inserted}"
    );

    let queries = ["https", "github", "function", "invoice"];
    for q in queries {
        let hits = store.search(q, ClipboardFilter::All);
        assert!(!hits.is_empty(), "expected clipboard matches for `{q}`");
    }
    bench_hotpath(
        "clipboard_search_2000",
        "us/query",
        queries.len() as u64,
        || {
            for q in queries {
                let hits = store.search(black_box(q), ClipboardFilter::All);
                black_box(hits);
            }
        },
    )
}

fn bench_clipboard_model_build_1000() -> BenchResult {
    let items = build_synthetic_clipboard_items(1_000, 25);
    let probe = clipboard_model(
        "",
        &items,
        ClipboardViewFilter::All,
        0,
        0,
        true,
        |_, _, _| None,
        |_| None,
    );
    assert_eq!(probe.rows.len(), 1_000);

    bench_hotpath("clipboard_model_build_1000", "us/rebuild", 1, || {
        let model = clipboard_model(
            black_box(""),
            black_box(&items),
            ClipboardViewFilter::All,
            0,
            0,
            true,
            |_, _, _| None,
            |_| None,
        );
        black_box(model);
    })
}

fn bench_emoji_search_2136() -> BenchResult {
    let index = EmojiIndex::load();
    assert!(index.entries().len() >= 2_000);
    let mut freq = FrequentEmojiStore::in_memory();
    let base_ts: i64 = 1_784_898_300_000;
    let step = (index.entries().len() / 25).max(1);
    for k in 0..25 {
        let entry = &index.entries()[(k * step) % index.entries().len()];
        for _ in 0..((k % 5) + 1) {
            freq.record_at(&entry.glyph, base_ts + (k as i64) * 10_000);
        }
    }

    let queries = ["fire", "smile", "heart", "rocket", "check", "star"];
    for q in queries {
        let hits = index.search(q, &freq, 160);
        assert!(!hits.is_empty(), "expected emoji matches for `{q}`");
    }
    bench_hotpath(
        "emoji_search_2136",
        "us/query",
        queries.len() as u64,
        || {
            for q in queries {
                let hits = index.search(black_box(q), &freq, 160);
                black_box(hits);
            }
        },
    )
}

fn bench_files_fts_search_5000() -> BenchResult {
    let tmp = TempDirGuard::new("files_fts");
    let db_path = tmp.path().join("file-index.sqlite3");
    let mut store = IndexStore::open(&db_path).expect("open file index store");
    let home = PathBuf::from("C:\\Users\\benchuser");

    let folders = [
        "Documents",
        "Documents\\Reports",
        "Documents\\Invoices",
        "Documents\\Café",
        "Documents\\Projets\\Été",
        "Desktop",
        "Downloads",
        "Projects\\yal\\src",
        "Projects\\webapp\\src",
        "Projects\\analytics\\notebooks",
    ];
    let extensions = [
        "pdf", "rs", "md", "txt", "docx", "xlsx", "json", "toml", "csv", "png",
    ];
    let base_mtime: i64 = 1_784_898_300_000_000_000;

    let mut dirs_meta: Vec<(String, i64)> = Vec::with_capacity(50);
    let mut total_entries = 0usize;
    for d in 0..50usize {
        let folder = folders[d % folders.len()];
        let sub = if d < folders.len() {
            format!("C:\\Users\\benchuser\\{folder}")
        } else {
            format!("C:\\Users\\benchuser\\{folder}\\batch_{d:02}")
        };
        dirs_meta.push((sub.clone(), base_mtime - (d as i64) * 1_000_000_000));
        let mut rows = Vec::with_capacity(100);
        for f in 0..100usize {
            let idx = d * 100 + f;
            let name = match idx % 10 {
                0 => format!("annual_report_{idx:04}.pdf"),
                1 if f == 1 => "main.rs".to_string(),
                1 => format!("module_main_{idx:04}.rs"),
                2 => format!("client_invoice_2026_{idx:04}.pdf"),
                3 => format!("café_budget_{idx:04}.xlsx"),
                4 => format!("résumé_candidat_{idx:04}.docx"),
                5 => format!("camera_capture_{idx:04}.png"),
                6 => format!("quarterly_report_summary_{idx:04}.md"),
                7 => format!("énergie_données_{idx:04}.csv"),
                _ => format!(
                    "project_asset_{idx:04}.{}",
                    extensions[idx % extensions.len()]
                ),
            };
            let path = format!("{sub}\\{name}");
            rows.push(FileEntry {
                path,
                name,
                parent: sub.clone(),
                size: 1024 + (idx as u64 * 137) % 500_000,
                modified_ns: base_mtime - (idx as i64) * 60_000_000_000,
                is_dir: false,
            });
        }
        total_entries += rows.len();
        store.rewrite_entries(&sub, &rows);
    }
    store.remember_dirs(&dirs_meta);
    assert_eq!(total_entries, 5_000);

    let queries = ["report", "main.rs", "invoice pdf", "ca", "é"];
    for q in queries {
        let cands = store.search_candidates(q, 200).expect("search candidates");
        let ranked = tc_files::search::search(&cands, q, &home, 60);
        assert!(!ranked.is_empty(), "expected file search matches for `{q}`");
    }

    let result = bench_hotpath(
        "files_fts_search_5000",
        "us/query",
        queries.len() as u64,
        || {
            for q in queries {
                let cands = store
                    .search_candidates(black_box(q), 200)
                    .expect("search candidates");
                let ranked = tc_files::search::search(&cands, black_box(q), &home, 60);
                black_box(ranked);
            }
        },
    );
    let _ = store.close();
    result
}

fn bench_snippets_expand_complex() -> BenchResult {
    let ctx = ExpansionContext::new(
        vec![
            "  https://github.com/yal-org/yal/pull/42  ".to_string(),
            "previous clip".to_string(),
        ],
        "selected text",
        fixed_timestamp(),
        "en_US_POSIX",
        TzOffset::UTC,
    )
    .with_uuid_factory(|| "550e8400-e29b-41d4-a716-446655440000".to_string());

    let mut args = BTreeMap::new();
    args.insert("ticket".to_string(), "YAL-128".to_string());

    let sig_body = "Best regards,\n{argument name=\"user\" default=\"Alice\"}\nSent on {date format=\"yyyy-MM-dd\"}";
    let sig = StoredSnippet::for_content("/bench/sig.md", Snippet::new("sig", sig_body), sig_body);
    let complex_text = "Hi {argument name=\"user\" default=\"Alice\"},\n\
        Follow-up due {date offset=\"+3d\"} (ref {argument name=\"ticket\" default=\"N/A\"}).\n\
        Link: {clipboard | trim}\n\
        Notes: {cursor}\n\
        {snippet:sig}";
    let complex_stored = StoredSnippet::for_content(
        "/bench/followup.md",
        Snippet::new("followup", complex_text),
        complex_text,
    );
    let all_snippets = vec![sig, complex_stored.clone()];

    let direct_probe =
        SnippetTemplateEngine::expand_text(complex_text, &ctx, &args, ValueEncoding::None);
    assert!(direct_probe.text.contains("Alice"));
    assert!(direct_probe.cursor_offset_from_end.is_some());

    let nested_probe = SnippetTemplateEngine::expand(&complex_stored, &all_snippets, &ctx, &args);
    assert!(nested_probe.text.contains("Best regards,"));
    assert!(nested_probe.cursor_offset_from_end.is_some());

    bench_hotpath("snippets_expand_complex", "us/expansion", 2, || {
        let r1 = SnippetTemplateEngine::expand_text(
            black_box(complex_text),
            &ctx,
            &args,
            ValueEncoding::None,
        );
        black_box(r1);
        let r2 = SnippetTemplateEngine::expand(
            black_box(&complex_stored),
            black_box(&all_snippets),
            &ctx,
            &args,
        );
        black_box(r2);
    })
}

fn bench_ui_settings_and_contrast() -> BenchResult {
    let snap = SettingsSnapshot {
        translate_provider: "OpenAI-Compatible".to_string(),
        action_hotkeys: vec![
            ActionHotkeyEntry {
                entry_id: "command:clipboard-history".to_string(),
                label: "Clipboard History".to_string(),
                shortcut: "Alt+V".to_string(),
            },
            ActionHotkeyEntry {
                entry_id: "command:search-emoji".to_string(),
                label: "Emoji & Symbols".to_string(),
                shortcut: "Ctrl+Alt+E".to_string(),
            },
            ActionHotkeyEntry {
                entry_id: "command:search-snippets".to_string(),
                label: "Snippets".to_string(),
                shortcut: "Ctrl+Alt+S".to_string(),
            },
            ActionHotkeyEntry {
                entry_id: "command:search-files".to_string(),
                label: "Search Files".to_string(),
                shortcut: "Alt+F".to_string(),
            },
            ActionHotkeyEntry {
                entry_id: "command:screen-ocr".to_string(),
                label: "Extract Text (OCR)".to_string(),
                shortcut: "Ctrl+Alt+O".to_string(),
            },
            ActionHotkeyEntry {
                entry_id: "command:screen-translate".to_string(),
                label: "Translate Screen (Lens)".to_string(),
                shortcut: "Ctrl+Alt+L".to_string(),
            },
        ],
        ..SettingsSnapshot::default()
    };
    let queries = ["deepl", "hotkey", ""];
    let dark_bgs = [Color::rgb(0x16, 0x18, 0x1d), Color::rgb(0x22, 0x26, 0x2f)];
    let light_bgs = [Color::rgb(0xf6, 0xf7, 0xf9), Color::rgb(0xe8, 0xec, 0xf2)];
    let fg_palette = [
        Color::rgb(0x63, 0x66, 0xf1),
        Color::rgb(0x38, 0xbd, 0xf8),
        Color::rgb(0x7c, 0x3a, 0xed),
        Color::rgb(0x4b, 0x55, 0x63),
        Color::rgb(0x9c, 0xa3, 0xaf),
        Color::rgb(0xec, 0x48, 0x99),
        Color::rgb(0x10, 0xb9, 0x81),
        Color::rgb(0xf5, 0x9e, 0x0b),
        Color::rgb(0xef, 0x44, 0x44),
        Color::rgb(0x3b, 0x82, 0xf6),
    ];

    bench_hotpath("ui_settings_and_contrast", "us/batch", 1, || {
        let mut view = SettingsViewState::new(snap.clone());
        for q in queries {
            view.category = SettingsCategory::General;
            view.search_query = black_box(q).to_string();
            let layout = view.build_content_layout();
            view.clamp_scroll(&layout);
            let h1 = view.hit_test(900.0, 20.0, &layout);
            let h2 = view.hit_test(100.0, 140.0, &layout);
            let h3 = view.hit_test(450.0, 180.0, &layout);
            let h4 = view.hit_test(600.0, 320.0, &layout);
            black_box((layout.blocks.len(), h1, h2, h3, h4));
        }
        for cat in [SettingsCategory::Hotkeys, SettingsCategory::Translate] {
            view.search_query.clear();
            view.category = cat;
            let layout = view.build_content_layout();
            let h = view.hit_test(520.0, 240.0, &layout);
            black_box((layout.hits.len(), h));
        }
        for i in 0..200usize {
            let fg = fg_palette[i % fg_palette.len()];
            let bgs = if i % 2 == 0 { &dark_bgs } else { &light_bgs };
            let adjusted = black_box(fg).contrast_adjust(bgs, 4.5);
            black_box(adjusted);
        }
    })
}

fn print_summary_table(results: &[BenchResult]) {
    println!();
    println!(
        "{:<28} {:<13} {:>12} {:>12} {:>12} {:>12}",
        "Benchmark", "Unit", "Median (us)", "Min (us)", "Max (us)", "Ops/Batch"
    );
    println!("{}", "-".repeat(94));
    for r in results {
        println!(
            "{:<28} {:<13} {:>12.3} {:>12.3} {:>12.3} {:>12}",
            r.name, r.unit, r.median_us, r.min_us, r.max_us, r.ops_per_batch
        );
    }
    println!();
}

#[test]
#[ignore]
fn run_hotpath_benchmarks() {
    let results = vec![
        bench_calc_miss_path(),
        bench_calc_hit_path(),
        bench_search_rank_1000(),
        bench_launcher_keystroke_full(),
        bench_clipboard_search_2000(),
        bench_clipboard_model_build_1000(),
        bench_emoji_search_2136(),
        bench_files_fts_search_5000(),
        bench_snippets_expand_complex(),
        bench_ui_settings_and_contrast(),
    ];

    print_summary_table(&results);

    if let Ok(out_path) = std::env::var("YAL_BENCH_OUT") {
        if !out_path.trim().is_empty() {
            let path = PathBuf::from(&out_path);
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).expect("create YAL_BENCH_OUT parent dir");
                }
            }
            let report = BenchReport {
                profile: if cfg!(debug_assertions) {
                    "debug"
                } else {
                    "release"
                },
                batches: MEASURED_BATCHES,
                benchmarks: results,
            };
            let json = serde_json::to_string_pretty(&report).expect("serialize benchmark JSON");
            std::fs::write(&path, json).expect("write YAL_BENCH_OUT JSON");
            println!("Wrote benchmark JSON to {}", path.display());
        }
    }
}
