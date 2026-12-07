use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use proptest::prelude::*;
use tc_backup::{
    export_backup, import_backup, BackupArchive, BackupError, BackupPayload, BACKUP_SCHEMA,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("yal-proptest-backup-{tag}-{pid}-{id}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn safe_md_stem_strategy() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop::sample::select(
            ('a'..='z')
                .chain('0'..='9')
                .chain(['-', '_'])
                .collect::<Vec<char>>(),
        ),
        2..=12,
    )
    .prop_map(|chars| format!("item_{}", chars.into_iter().collect::<String>()))
}

fn arbitrary_utf8_content() -> impl Strategy<Value = String> {
    prop_oneof![
        proptest::collection::vec(any::<char>(), 0..=80)
            .prop_map(|chars| chars.into_iter().collect::<String>()),
        prop::sample::select(vec![
            r#"{"theme":"dark","gap":12}"#.to_string(),
            "---\nname: \"Sig\"\n---\nHello, 微信 & Café 🚀\r\n".to_string(),
            String::new(),
        ]),
    ]
}

fn valid_files_map_strategy() -> impl Strategy<Value = BTreeMap<String, String>> {
    (
        proptest::collection::btree_map(
            prop::sample::select(vec![
                "settings.json".to_string(),
                "launcher-ranking.json".to_string(),
                "favorites.json".to_string(),
                "quicklinks.json".to_string(),
                "emoji-pins.json".to_string(),
                "emoji-frequency.json".to_string(),
                "calc-history.json".to_string(),
                "color-history.json".to_string(),
                "commands.json".to_string(),
            ]),
            arbitrary_utf8_content(),
            1..=5,
        ),
        proptest::collection::btree_map(
            (
                prop::sample::select(vec!["snippets", "notes"]),
                safe_md_stem_strategy(),
            )
                .prop_map(|(dir, stem)| format!("{dir}/{stem}.md")),
            arbitrary_utf8_content(),
            0..=4,
        ),
    )
        .prop_map(|(mut root, md)| {
            root.extend(md);
            root
        })
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        cases: 32,
        ..ProptestConfig::default()
    })]

    // 1. Random settings, snippets, and notes maps: export -> verify -> import round-trips
    //    every file identically and never sweeps unrelated files.
    #[test]
    fn export_verify_restore_round_trips_cleanly(
        files in valid_files_map_strategy(),
    ) {
        let base = unique_temp_dir("rt");
        let src = base.join("src");
        let dst = base.join("dst");
        let out_file = base.join("archive.yalbackup.json");
        std::fs::create_dir_all(&src).expect("src dir");
        std::fs::create_dir_all(&dst).expect("dst dir");

        for (rel, content) in &files {
            let path = src.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("parent dir");
            }
            std::fs::write(&path, content).expect("write source file");
        }
        // Unrelated file must never be exported.
        std::fs::write(src.join("untracked.secret"), "ignore-me").expect("write secret");

        let collected = BackupArchive::collect(&src).expect("collect succeeds");
        collected.verify().expect("collected archive verifies");
        prop_assert_eq!(&collected.payload.files, &files);

        let export_sum = export_backup(&src, &out_file).expect("export succeeds");
        prop_assert_eq!(export_sum.files_processed, files.len());

        let import_sum = import_backup(&out_file, &dst).expect("import succeeds");
        prop_assert_eq!(import_sum.files_processed, files.len());

        for (rel, expected_content) in &files {
            let restored = std::fs::read_to_string(dst.join(rel)).expect("read restored file");
            prop_assert_eq!(&restored, expected_content, "mismatch for `{}`", rel);
        }
        prop_assert!(!dst.join("untracked.secret").exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        cases: 256,
        ..ProptestConfig::default()
    })]

    // 2. Tamper detection: flipping ANY single bit in the SHA-256 digest or mutating ANY
    //    byte in the payload files or timestamp ALWAYS fails SHA-256 verification.
    #[test]
    fn single_bit_or_byte_tampering_always_fails_sha256_verification(
        files in valid_files_map_strategy(),
        created_at_secs in any::<i64>(),
        digest_byte_idx in 0usize..32usize,
        bit_mask in 1u8..=255u8,
        time_delta in 1i64..=1_000_000i64,
    ) {
        let payload = BackupPayload {
            created_at_secs,
            files,
        };
        let canonical = serde_json::to_vec(&payload).expect("canonical json");
        let digest_bytes = {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(&canonical);
            hasher.finalize()
        };
        let valid_archive = BackupArchive {
            schema: BACKUP_SCHEMA.to_string(),
            sha256: hex::encode(digest_bytes),
            payload,
        };
        prop_assert!(valid_archive.verify().is_ok());

        // (a) Flip bits in one byte of the 32-byte SHA-256 digest.
        let mut flipped_digest = digest_bytes;
        flipped_digest[digest_byte_idx] ^= bit_mask;
        let mut bad_digest_archive = valid_archive.clone();
        bad_digest_archive.sha256 = hex::encode(flipped_digest);
        prop_assert!(matches!(
            bad_digest_archive.verify(),
            Err(BackupError::ChecksumMismatch)
        ));

        // (b) Tamper with created_at_secs without updating digest.
        let mut bad_time_archive = valid_archive.clone();
        bad_time_archive.payload.created_at_secs = created_at_secs.wrapping_add(time_delta);
        prop_assert!(matches!(
            bad_time_archive.verify(),
            Err(BackupError::ChecksumMismatch)
        ));

        // (c) Tamper with one file's content by flipping a bit or appending a byte.
        let mut bad_content_archive = valid_archive;
        if let Some((_, first_val)) = bad_content_archive.payload.files.iter_mut().next() {
            let mut bytes = first_val.as_bytes().to_vec();
            if bytes.is_empty() {
                bytes.push(b'x');
            } else {
                bytes[0] ^= 0x01;
            }
            *first_val = String::from_utf8(bytes).unwrap_or_else(|_| format!("{first_val}!"));
            prop_assert!(matches!(
                bad_content_archive.verify(),
                Err(BackupError::ChecksumMismatch)
            ));
        }
    }

    // 3. Arbitrary random, corrupt, or truncated byte slices fed to backup reader/validator
    //    NEVER panic.
    #[test]
    fn corrupt_or_truncated_bytes_never_panic(
        raw_bytes in proptest::collection::vec(any::<u8>(), 0..=256),
        files in valid_files_map_strategy(),
        cut_ratio in 0.0f64..1.0f64,
    ) {
        if let Ok(parsed) = serde_json::from_slice::<BackupArchive>(&raw_bytes) {
            let _ = parsed.verify();
        }

        // Also test arbitrary truncation of a valid serialized BackupArchive JSON.
        let payload = BackupPayload {
            created_at_secs: 1_700_000_000,
            files,
        };
        let canonical = serde_json::to_vec(&payload).expect("canonical");
        let sha256 = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(&canonical);
            hex::encode(h.finalize())
        };
        let archive = BackupArchive {
            schema: BACKUP_SCHEMA.to_string(),
            sha256,
            payload,
        };
        let full_json = serde_json::to_vec_pretty(&archive).expect("pretty json");
        let cut = ((full_json.len() as f64 * cut_ratio) as usize).min(full_json.len().saturating_sub(1));
        let truncated = &full_json[..cut];
        prop_assert!(serde_json::from_slice::<BackupArchive>(truncated).is_err());
    }

    // 4. Path-traversal, absolute paths, Windows device names, illegal characters, and
    //    unapproved file locations are ALWAYS rejected even when sealed with a valid SHA-256.
    #[test]
    fn unsafe_and_traversal_paths_are_always_rejected_even_with_valid_digest(
        bad_path in prop_oneof![
            prop::sample::select(vec![
                "".to_string(),
                "../evil.json".to_string(),
                "..\\evil.json".to_string(),
                "snippets/../settings.json".to_string(),
                "snippets/..\\evil.md".to_string(),
                "C:\\evil.md".to_string(),
                "C:/evil.md".to_string(),
                "/etc/passwd".to_string(),
                "\\Windows\\System32\\cmd.exe".to_string(),
                "snippets/sub/nested.md".to_string(),
                "notes/CON.md".to_string(),
                "notes/prn.md".to_string(),
                "notes/aux.md".to_string(),
                "notes/NUL.md".to_string(),
                "snippets/COM1.md".to_string(),
                "snippets/LPT9.md".to_string(),
                "snippets/.hidden.md".to_string(),
                "snippets/bad?.md".to_string(),
                "snippets/bad*.md".to_string(),
                "snippets/bad|.md".to_string(),
                "snippets/bad<.md".to_string(),
                "snippets/bad>.md".to_string(),
                "snippets/bad\".md".to_string(),
                "snippets/bad:stream.md".to_string(),
                "snippets/not-markdown.txt".to_string(),
                "unapproved-root.json".to_string(),
            ]),
            safe_md_stem_strategy().prop_map(|s| format!("../{s}.md")),
            safe_md_stem_strategy().prop_map(|s| format!("..\\{s}.md")),
            safe_md_stem_strategy().prop_map(|s| format!("C:\\{s}.md")),
            safe_md_stem_strategy().prop_map(|s| format!("snippets/sub/{s}.md")),
        ],
        content in arbitrary_utf8_content(),
    ) {
        let mut files = BTreeMap::new();
        files.insert(bad_path.clone(), content);
        let payload = BackupPayload {
            created_at_secs: 0,
            files,
        };
        let canonical = serde_json::to_vec(&payload).expect("canonical");
        let sha256 = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(&canonical);
            hex::encode(h.finalize())
        };
        let archive = BackupArchive {
            schema: BACKUP_SCHEMA.to_string(),
            sha256,
            payload,
        };
        let res = archive.verify();
        prop_assert!(
            matches!(res, Err(BackupError::UnsafePath(_))),
            "expected UnsafePath for `{bad_path}`, got {res:?}"
        );
    }

    // 5. Unsupported schema strings are always rejected with BackupError::UnsupportedSchema.
    #[test]
    fn unsupported_schemas_are_always_rejected(
        bad_schema in proptest::collection::vec(any::<char>(), 0..=32)
            .prop_map(|chars| chars.into_iter().collect::<String>())
            .prop_filter("not valid schema", |s| s != BACKUP_SCHEMA),
    ) {
        let payload = BackupPayload {
            created_at_secs: 0,
            files: BTreeMap::new(),
        };
        let canonical = serde_json::to_vec(&payload).expect("canonical");
        let sha256 = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(&canonical);
            hex::encode(h.finalize())
        };
        let archive = BackupArchive {
            schema: bad_schema.clone(),
            sha256,
            payload,
        };
        prop_assert!(matches!(
            archive.verify(),
            Err(BackupError::UnsupportedSchema(s)) if s == bad_schema
        ));
    }
}
