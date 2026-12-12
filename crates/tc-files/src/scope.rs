//! The search scopes and the ignore patterns.
//!
//! Upstream indexes the folders the user picks, and never indexes anything
//! else: an empty scope list indexes nothing, and there is no fall back to the
//! home folder. The user also writes rules that keep whole folders out of
//! the index.
//!
//! The three kinds of rule are upstream's:
//!
//! | Pattern | Checked against | Example |
//! | --- | --- | --- |
//! | a plain word | any folder or name | `node_modules` |
//! | one with `*` `?` `[` | any folder or name | `*.tmp` |
//! | one containing `/`, or starting `~/` | the whole path | `~/Movies` |
//!
//! Matching is case-insensitive, and `*` matches `/` as well, so a
//! `**/…/**` pattern works as it is written. A path rule that starts with `~`
//! is matched against the home folder, the same way a scope is stored.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The name the home folder is written as in a stored scope and in a rule.
///
/// A scope saved as `~/Documents` still points at the home folder on
/// another machine, which is what makes a backup portable.
pub const HOME_PREFIX: &str = "~";

/// One indexed folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    /// The folder to index.
    pub path: PathBuf,
}

impl Scope {
    /// A scope for a folder.
    pub fn new(path: impl Into<PathBuf>) -> Scope {
        Scope { path: path.into() }
    }
}

/// The folders to index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeList {
    scopes: Vec<Scope>,
}

impl ScopeList {
    /// A list of scopes. An empty list indexes nothing.
    pub fn new(scopes: Vec<PathBuf>) -> ScopeList {
        ScopeList {
            scopes: scopes.into_iter().map(Scope::new).collect(),
        }
    }

    /// Whether the list is empty. An empty list indexes nothing at all.
    pub fn is_empty(&self) -> bool {
        self.scopes.is_empty()
    }

    /// How many scopes there are.
    pub fn len(&self) -> usize {
        self.scopes.len()
    }

    /// The scopes themselves.
    pub fn scopes(&self) -> &[Scope] {
        &self.scopes
    }

    /// The folders to index.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.scopes.iter().map(|scope| scope.path.clone()).collect()
    }

    /// The list as it is written to the settings file, with the home folder
    /// written as `~`.
    pub fn to_stored(&self, home: &Path) -> Vec<String> {
        self.scopes
            .iter()
            .map(|scope| stored_path(&scope.path, home))
            .collect()
    }

    /// The list read back from the settings file, with `~` expanded against
    /// the given home folder.
    pub fn from_stored(stored: &[String], home: &Path) -> ScopeList {
        ScopeList::new(
            stored
                .iter()
                .map(|text| expanded_path(text, home))
                .collect(),
        )
    }
}

/// A path written the way the settings file holds it: the home folder as `~`.
pub fn stored_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => format!("{HOME_PREFIX}/"),
        Ok(rest) => {
            let rest = rest.to_string_lossy().replace('\\', "/");
            format!("{HOME_PREFIX}/{rest}")
        }
        Err(_) => path.to_string_lossy().replace('\\', "/"),
    }
}

/// A path read back from the settings file: `~` expanded against the home
/// folder.
pub fn expanded_path(text: &str, home: &Path) -> PathBuf {
    let trimmed = text.trim();
    if trimmed == HOME_PREFIX {
        return home.to_path_buf();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home.join(rest.replace('/', "\\"));
    }
    PathBuf::from(trimmed)
}

/// What kind of rule a pattern is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnorePatternKind {
    /// A plain word: it matches any folder or name that contains it.
    Word,
    /// An exact folder or file name (case-insensitive), used for built-in defaults
    /// so rules like `build`, `dist`, `obj`, `target`, or `Windows` never drop
    /// legitimate files such as `build.rs`, `distance.rs`, `object.rs`, or `tc-windows`.
    Exact,
    /// A pattern with a `*`, a `?` or a `[` in it.
    Glob,
    /// A rule that contains a `/`: it matches the whole path.
    Path,
}

/// One rule that keeps things out of the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnorePattern {
    /// The kind of rule.
    pub kind: IgnorePatternKind,
    /// The rule itself.
    pub text: String,
}

impl IgnorePattern {
    /// An exact case-insensitive name rule (matches only when `name` equals `text`).
    pub fn exact(text: &str) -> IgnorePattern {
        IgnorePattern {
            kind: IgnorePatternKind::Exact,
            text: text.trim().to_string(),
        }
    }

    /// Read a rule from what the user typed, and work out what kind it is.
    ///
    /// A pattern with a wildcard in it is a pattern even when it also has a
    /// `/` in it: upstream's `**/…/**` rules work as they are written, and
    /// `*` matches `/` as well.
    pub fn parse(text: &str) -> IgnorePattern {
        let trimmed = text.trim().to_string();
        let kind = if trimmed.contains('*') || trimmed.contains('?') || trimmed.contains('[') {
            IgnorePatternKind::Glob
        } else if trimmed.contains('/') {
            IgnorePatternKind::Path
        } else {
            IgnorePatternKind::Word
        };
        IgnorePattern {
            kind,
            text: trimmed,
        }
    }

    /// Whether the rule keeps a folder or a name out of the index.
    ///
    /// A path rule is matched against the whole path with `/` separators, so
    /// a rule written the way a person writes it works on Windows too. A rule
    /// that starts with `~` is matched against the home folder.
    pub fn matches(&self, name: &str, path: &Path, home: &Path) -> bool {
        if self.text.is_empty() {
            return false;
        }
        match self.kind {
            IgnorePatternKind::Word => name.to_lowercase().contains(&self.text.to_lowercase()),
            IgnorePatternKind::Exact => name.to_lowercase() == self.text.to_lowercase(),
            IgnorePatternKind::Glob => {
                if self.text.contains('/') {
                    glob_matches(&self.text.to_lowercase(), &path_text(path, home))
                } else {
                    glob_matches(&self.text.to_lowercase(), &name.to_lowercase())
                }
            }
            IgnorePatternKind::Path => {
                let rule = self.text.replace('\\', "/").to_lowercase();
                let rule = if let Some(rest) = rule.strip_prefix("~/") {
                    format!("{}/{}", path_text(home, home).trim_end_matches('/'), rest)
                } else {
                    rule
                };
                path_text(path, home).contains(&rule)
            }
        }
    }
}

/// Normalize a path string by replacing `\` with `/` and converting to lower
/// case, appending the result to `out`.
fn push_normalized_path(out: &mut String, input: &str) {
    if input.is_ascii() {
        out.reserve(input.len());
        for b in input.bytes() {
            let mapped = if b == b'\\' {
                b'/'
            } else {
                b.to_ascii_lowercase()
            };
            out.push(mapped as char);
        }
    } else {
        out.push_str(&input.replace('\\', "/").to_lowercase());
    }
}

/// A path written with `/` separators and in lower case.
fn path_text(path: &Path, home: &Path) -> String {
    if let Ok(rest) = path.strip_prefix(home) {
        let rest_cow = rest.to_string_lossy();
        if rest_cow.is_empty() {
            return format!("{HOME_PREFIX}/");
        }
        let mut out = String::with_capacity(HOME_PREFIX.len() + 1 + rest_cow.len());
        out.push_str(HOME_PREFIX);
        out.push('/');
        push_normalized_path(&mut out, &rest_cow);
        return out;
    }
    let text_cow = path.to_string_lossy();
    let mut out = String::with_capacity(text_cow.len());
    push_normalized_path(&mut out, &text_cow);
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GlobToken {
    Star,
    AnyChar,
    Literal(char),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

fn compile_glob(shape: &[char]) -> Vec<GlobToken> {
    let mut tokens = Vec::with_capacity(shape.len());
    let mut i = 0usize;
    while i < shape.len() {
        match shape[i] {
            '*' => {
                if !matches!(tokens.last(), Some(GlobToken::Star)) {
                    tokens.push(GlobToken::Star);
                }
                i += 1;
            }
            '?' => {
                tokens.push(GlobToken::AnyChar);
                i += 1;
            }
            '[' => {
                if let Some(offset) = shape[i..].iter().position(|c| *c == ']') {
                    if offset > 1 {
                        let close = i + offset;
                        let class = &shape[i + 1..close];
                        let negated = class.first() == Some(&'!');
                        let class = if negated { &class[1..] } else { class };
                        let mut ranges = Vec::new();
                        let mut idx = 0usize;
                        while idx < class.len() {
                            if idx + 2 < class.len() && class[idx + 1] == '-' {
                                ranges.push((class[idx], class[idx + 2]));
                                idx += 3;
                            } else {
                                ranges.push((class[idx], class[idx]));
                                idx += 1;
                            }
                        }
                        tokens.push(GlobToken::Class { negated, ranges });
                        i = close + 1;
                        continue;
                    }
                }
                // A `[` with no class after it is a plain character.
                tokens.push(GlobToken::Literal('['));
                i += 1;
            }
            wanted => {
                tokens.push(GlobToken::Literal(wanted));
                i += 1;
            }
        }
    }
    tokens
}

fn token_matches(token: &GlobToken, ch: char) -> bool {
    match token {
        GlobToken::AnyChar => true,
        GlobToken::Literal(wanted) => ch == *wanted,
        GlobToken::Class { negated, ranges } => {
            let hit = ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi);
            hit != *negated
        }
        GlobToken::Star => false,
    }
}

fn glob_tokens_match(tokens: &[GlobToken], text: &[char]) -> bool {
    let mut ti = 0usize;
    let mut ni = 0usize;
    let mut star_ti: Option<usize> = None;
    let mut star_ni = 0usize;

    while ni < text.len() {
        if ti < tokens.len() && matches!(tokens[ti], GlobToken::Star) {
            star_ti = Some(ti);
            star_ni = ni;
            ti += 1;
        } else if ti < tokens.len() && token_matches(&tokens[ti], text[ni]) {
            ti += 1;
            ni += 1;
        } else if let Some(saved_ti) = star_ti {
            star_ni += 1;
            ni = star_ni;
            ti = saved_ti + 1;
        } else {
            return false;
        }
    }

    while ti < tokens.len() && matches!(tokens[ti], GlobToken::Star) {
        ti += 1;
    }

    ti == tokens.len()
}

/// Whether a name matches a shape.
///
/// `*` stands for any run of characters, `/` included; `?` for exactly one
/// character; `[abc]` and `[a-z]` for a character class.
pub fn glob_matches(shape: &str, name: &str) -> bool {
    let shape: Vec<char> = shape.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let tokens = compile_glob(&shape);
    glob_tokens_match(&tokens, &name)
}

/// Pre-compiled representation of an `IgnoreRules` list for fast matching.
#[derive(Debug, Clone, Default)]
struct CompiledIgnoreRules {
    exact: HashSet<String>,
    words: Vec<String>,
    paths: Vec<String>,
    name_globs: Vec<Vec<GlobToken>>,
    path_globs: Vec<Vec<GlobToken>>,
}

impl CompiledIgnoreRules {
    fn from_patterns(patterns: &[IgnorePattern]) -> Self {
        let mut compiled = Self::default();
        for pattern in patterns {
            if pattern.text.is_empty() {
                continue;
            }
            match pattern.kind {
                IgnorePatternKind::Exact => {
                    compiled.exact.insert(pattern.text.to_lowercase());
                }
                IgnorePatternKind::Word => {
                    compiled.words.push(pattern.text.to_lowercase());
                }
                IgnorePatternKind::Glob => {
                    let shape: Vec<char> = pattern.text.to_lowercase().chars().collect();
                    let tokens = compile_glob(&shape);
                    if pattern.text.contains('/') {
                        compiled.path_globs.push(tokens);
                    } else {
                        compiled.name_globs.push(tokens);
                    }
                }
                IgnorePatternKind::Path => {
                    let mut normalized = String::with_capacity(pattern.text.len());
                    push_normalized_path(&mut normalized, &pattern.text);
                    compiled.paths.push(normalized);
                }
            }
        }
        compiled
    }

    fn has_name_rules(&self) -> bool {
        !self.exact.is_empty() || !self.words.is_empty() || !self.name_globs.is_empty()
    }

    fn has_path_rules(&self) -> bool {
        !self.paths.is_empty() || !self.path_globs.is_empty()
    }
}

/// The rules that keep things out of the index.
#[derive(Debug, Clone, Default)]
pub struct IgnoreRules {
    patterns: Vec<IgnorePattern>,
    compiled: CompiledIgnoreRules,
}

impl PartialEq for IgnoreRules {
    fn eq(&self, other: &Self) -> bool {
        self.patterns == other.patterns
    }
}

impl Eq for IgnoreRules {}

impl IgnoreRules {
    fn from_patterns(patterns: Vec<IgnorePattern>) -> IgnoreRules {
        let compiled = CompiledIgnoreRules::from_patterns(&patterns);
        IgnoreRules { patterns, compiled }
    }

    /// The rules the user wrote, with no built-in rules at all.
    pub fn empty() -> IgnoreRules {
        IgnoreRules::default()
    }

    /// The built-in rules plus the user's own.
    ///
    /// Upstream starts from a list of built-in rules - build trees, caches
    /// and the busiest parts of the system folders - and the user may remove
    /// any of them.
    pub fn with_user_patterns(user: Vec<IgnorePattern>) -> IgnoreRules {
        let mut patterns = IgnoreRules::defaults().patterns;
        patterns.extend(user);
        IgnoreRules::from_patterns(patterns)
    }

    /// The built-in rules.
    ///
    /// Upstream's list is macOS-shaped; these are the Windows equivalents of
    /// the same kinds of folder: build trees and dependency folders, the
    /// caches, and the busiest parts of the system folders. Nothing else is
    /// skipped - upstream indexes hidden files, and so does this port.
    pub fn defaults() -> IgnoreRules {
        let exact_names = [
            // Build and dependency folders (exact names so `build.rs`, `distance.rs`,
            // `object.rs`, `targets.json`, `tc-windows` are never falsely dropped).
            "node_modules",
            ".git",
            "target",
            "__pycache__",
            "venv",
            ".venv",
            "dist",
            "build",
            "DerivedData",
            "obj",
            ".next",
            ".nuxt",
            ".svelte-kit",
            ".pytest_cache",
            ".mypy_cache",
            ".ruff_cache",
            // Caches and package toolchains.
            ".cache",
            ".npm",
            ".cargo",
            ".rustup",
            ".gradle",
            ".nuget",
            "unsloth_compiled_cache",
            "VirtualBox VMs",
            // The system folders that are never the user's own files.
            "AppData",
            "$RECYCLE.BIN",
            "System Volume Information",
            "ProgramData",
            "Windows",
            "Program Files",
            "Program Files (x86)",
        ];
        let path_rules = ["bin/Debug", "bin/Release"];

        let mut patterns: Vec<IgnorePattern> = exact_names
            .iter()
            .map(|text| IgnorePattern::exact(text))
            .collect();
        patterns.extend(path_rules.iter().map(|text| IgnorePattern::parse(text)));
        IgnoreRules::from_patterns(patterns)
    }

    /// The rules themselves.
    pub fn patterns(&self) -> &[IgnorePattern] {
        &self.patterns
    }

    /// Put the built-in rules back, keeping the user's own.
    pub fn restore_defaults(&mut self) {
        let user: Vec<IgnorePattern> = self
            .patterns
            .iter()
            .filter(|pattern| !default_texts().contains(&pattern.text))
            .cloned()
            .collect();
        self.patterns = IgnoreRules::defaults().patterns;
        self.patterns.extend(user);
        self.compiled = CompiledIgnoreRules::from_patterns(&self.patterns);
    }

    /// Remove one rule by its text.
    pub fn remove(&mut self, text: &str) {
        self.patterns.retain(|pattern| pattern.text != text);
        self.compiled = CompiledIgnoreRules::from_patterns(&self.patterns);
    }

    /// Whether a folder or a name is kept out of the index.
    ///
    /// A folder that matches is never entered and never recorded; a file that
    /// matches is never recorded, but the folder around it still is.
    pub fn is_ignored(&self, name: &str, path: &Path, home: &Path) -> bool {
        if self.compiled.has_name_rules() {
            let lower_name: Cow<'_, str> = if name
                .bytes()
                .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
            {
                Cow::Borrowed(name)
            } else {
                Cow::Owned(name.to_lowercase())
            };

            if self.compiled.exact.contains(lower_name.as_ref()) {
                return true;
            }
            if self
                .compiled
                .words
                .iter()
                .any(|word| lower_name.contains(word.as_str()))
            {
                return true;
            }
            if !self.compiled.name_globs.is_empty() {
                let name_chars: Vec<char> = lower_name.chars().collect();
                if self
                    .compiled
                    .name_globs
                    .iter()
                    .any(|tokens| glob_tokens_match(tokens, &name_chars))
                {
                    return true;
                }
            }
        }

        if self.compiled.has_path_rules() {
            let lower_path = path_text(path, home);
            if self
                .compiled
                .paths
                .iter()
                .any(|rule| lower_path.contains(rule.as_str()))
            {
                return true;
            }
            if !self.compiled.path_globs.is_empty() {
                let path_chars: Vec<char> = lower_path.chars().collect();
                if self
                    .compiled
                    .path_globs
                    .iter()
                    .any(|tokens| glob_tokens_match(tokens, &path_chars))
                {
                    return true;
                }
            }
        }

        false
    }
}

/// The texts of the built-in rules, so `restore_defaults` can tell them from
/// the user's own.
fn default_texts() -> Vec<String> {
    IgnoreRules::defaults()
        .patterns
        .iter()
        .map(|pattern| pattern.text.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("C:\\Users\\dabin")
    }

    #[test]
    fn an_empty_scope_list_indexes_nothing() {
        let scopes = ScopeList::new(Vec::new());
        assert!(scopes.is_empty());
        assert_eq!(scopes.len(), 0);
        assert!(scopes.paths().is_empty());
    }

    #[test]
    fn a_scope_keeps_its_folder() {
        let scopes = ScopeList::new(vec![PathBuf::from("C:\\Users\\dabin\\Documents")]);
        assert_eq!(scopes.len(), 1);
        assert_eq!(
            scopes.paths(),
            vec![PathBuf::from("C:\\Users\\dabin\\Documents")]
        );
    }

    #[test]
    fn the_home_folder_is_stored_with_a_tilde() {
        let scopes = ScopeList::new(vec![home().join("Documents"), home()]);
        let stored = scopes.to_stored(&home());
        assert_eq!(stored, vec!["~/Documents".to_string(), "~/".to_string()]);
    }

    #[test]
    fn a_stored_scope_is_read_back_against_the_home_folder() {
        let scopes =
            ScopeList::from_stored(&["~/Documents".to_string(), "~/".to_string()], &home());
        assert_eq!(scopes.paths(), vec![home().join("Documents"), home()]);
    }

    #[test]
    fn a_scope_outside_the_home_folder_is_stored_as_it_is() {
        let scopes = ScopeList::new(vec![PathBuf::from("D:\\Work")]);
        assert_eq!(scopes.to_stored(&home()), vec!["D:/Work".to_string()]);
    }

    #[test]
    fn a_plain_word_matches_any_name_that_contains_it() {
        let pattern = IgnorePattern::parse("node_modules");
        assert_eq!(pattern.kind, IgnorePatternKind::Word);
        assert!(pattern.matches("node_modules", Path::new("C:\\a\\node_modules"), &home()));
        assert!(pattern.matches("NODE_MODULES", Path::new("C:\\a\\NODE_MODULES"), &home()));
        assert!(!pattern.matches("src", Path::new("C:\\a\\src"), &home()));
    }

    #[test]
    fn a_rule_matches_whatever_the_case() {
        // "Matching isn't case-sensitive", upstream says, so a rule written
        // in capitals matches a name written in small letters, and the other
        // way round.
        let pattern = IgnorePattern::parse("Node_Modules");
        assert!(pattern.matches("node_modules", Path::new("C:\\a\\node_modules"), &home()));
        let pattern = IgnorePattern::parse("*.TMP");
        assert!(pattern.matches("a.tmp", Path::new("C:\\a\\a.tmp"), &home()));
        let pattern = IgnorePattern::parse("~/Movies");
        assert!(pattern.matches("Movies", Path::new("C:\\Users\\dabin\\Movies"), &home()));
    }

    #[test]
    fn a_star_matches_any_run_of_characters() {
        let pattern = IgnorePattern::parse("*.tmp");
        assert_eq!(pattern.kind, IgnorePatternKind::Glob);
        assert!(pattern.matches("scratch.tmp", Path::new("C:\\a\\scratch.tmp"), &home()));
        assert!(!pattern.matches("scratch.tmp.bak", Path::new("C:\\a\\x"), &home()));
    }

    #[test]
    fn a_star_matches_a_slash_as_well() {
        let pattern = IgnorePattern::parse("**/Movies/**");
        assert!(pattern.matches(
            "clip.mp4",
            Path::new("C:\\Users\\dabin\\Movies\\clip.mp4"),
            &home()
        ));
    }

    #[test]
    fn a_question_mark_matches_exactly_one_character() {
        let pattern = IgnorePattern::parse("a?c.txt");
        assert!(pattern.matches("abc.txt", Path::new("C:\\a\\abc.txt"), &home()));
        assert!(!pattern.matches("ac.txt", Path::new("C:\\a\\ac.txt"), &home()));
    }

    #[test]
    fn a_character_class_matches_the_characters_in_it() {
        let pattern = IgnorePattern::parse("file[0-9].txt");
        assert!(pattern.matches("file7.txt", Path::new("C:\\a\\file7.txt"), &home()));
        assert!(!pattern.matches("filex.txt", Path::new("C:\\a\\filex.txt"), &home()));
    }

    #[test]
    fn a_rule_with_a_slash_matches_the_whole_path() {
        let pattern = IgnorePattern::parse("~/Movies");
        assert_eq!(pattern.kind, IgnorePatternKind::Path);
        assert!(pattern.matches(
            "Movies",
            Path::new("C:\\Users\\dabin\\Movies\\clip.mp4"),
            &home()
        ));
        assert!(!pattern.matches(
            "Documents",
            Path::new("C:\\Users\\dabin\\Documents\\clip.mp4"),
            &home()
        ));
    }

    #[test]
    fn a_tilde_rule_does_not_match_another_machines_folder() {
        let pattern = IgnorePattern::parse("~/Movies");
        assert!(!pattern.matches("Movies", Path::new("D:\\Backup\\Movies\\clip.mp4"), &home()));
    }

    #[test]
    fn the_built_in_rules_keep_the_build_trees_out() {
        let rules = IgnoreRules::defaults();
        assert!(rules.is_ignored("node_modules", Path::new("C:\\a\\node_modules"), &home()));
        assert!(rules.is_ignored(".git", Path::new("C:\\a\\.git"), &home()));
        assert!(rules.is_ignored("DerivedData", Path::new("C:\\a\\DerivedData"), &home()));
    }

    #[test]
    fn the_built_in_rules_keep_the_system_folders_out() {
        let rules = IgnoreRules::defaults();
        assert!(rules.is_ignored("AppData", Path::new("C:\\Users\\dabin\\AppData"), &home()));
        assert!(rules.is_ignored("Program Files", Path::new("C:\\Program Files"), &home()));
        assert!(rules.is_ignored("$RECYCLE.BIN", Path::new("C:\\$RECYCLE.BIN"), &home()));
    }

    #[test]
    fn the_built_in_rules_do_not_skip_the_users_own_files() {
        let rules = IgnoreRules::defaults();
        assert!(!rules.is_ignored(
            "Documents",
            Path::new("C:\\Users\\dabin\\Documents"),
            &home()
        ));
        assert!(!rules.is_ignored(".config", Path::new("C:\\Users\\dabin\\.config"), &home()));
        assert!(!rules.is_ignored(
            "report.pdf",
            Path::new("C:\\Users\\dabin\\report.pdf"),
            &home()
        ));
    }

    #[test]
    fn a_users_own_rule_sits_next_to_the_built_in_ones() {
        let rules = IgnoreRules::with_user_patterns(vec![IgnorePattern::parse("drafts")]);
        assert!(rules.is_ignored("drafts", Path::new("C:\\a\\drafts"), &home()));
        assert!(rules.is_ignored("node_modules", Path::new("C:\\a\\node_modules"), &home()));
        assert!(rules.patterns().len() > IgnoreRules::defaults().patterns.len());
    }

    #[test]
    fn a_built_in_rule_can_be_removed() {
        let mut rules = IgnoreRules::defaults();
        let before = rules.patterns().len();
        rules.remove("node_modules");
        assert_eq!(rules.patterns().len(), before - 1);
        assert!(!rules.is_ignored("node_modules", Path::new("C:\\a\\node_modules"), &home()));
    }

    #[test]
    fn restoring_the_defaults_keeps_the_users_own_rules() {
        let mut rules = IgnoreRules::with_user_patterns(vec![IgnorePattern::parse("drafts")]);
        rules.remove("node_modules");
        rules.restore_defaults();
        assert!(rules.is_ignored("node_modules", Path::new("C:\\a\\node_modules"), &home()));
        assert!(rules.is_ignored("drafts", Path::new("C:\\a\\drafts"), &home()));
    }

    #[test]
    fn an_empty_rule_matches_nothing() {
        let pattern = IgnorePattern::parse("   ");
        assert!(!pattern.matches("anything", Path::new("C:\\a\\anything"), &home()));
    }

    #[test]
    fn all_default_noise_directories_are_ignored_while_user_files_remain() {
        let rules = IgnoreRules::defaults();
        let ignored_cases = [
            ("node_modules", "C:\\proj\\node_modules"),
            (".git", "C:\\proj\\.git"),
            ("target", "C:\\proj\\target"),
            ("AppData", "C:\\Users\\dabin\\AppData"),
            ("$Recycle.Bin", "C:\\$Recycle.Bin"),
            ("__pycache__", "C:\\proj\\__pycache__"),
            ("venv", "C:\\proj\\venv"),
            (".venv", "C:\\proj\\.venv"),
            (".cache", "C:\\Users\\dabin\\.cache"),
            (".npm", "C:\\Users\\dabin\\.npm"),
            ("dist", "C:\\proj\\dist"),
            ("build", "C:\\proj\\build"),
            ("DerivedData", "C:\\proj\\DerivedData"),
            (".cargo", "C:\\Users\\dabin\\.cargo"),
            (".rustup", "C:\\Users\\dabin\\.rustup"),
            (".gradle", "C:\\Users\\dabin\\.gradle"),
            (".nuget", "C:\\Users\\dabin\\.nuget"),
            ("obj", "C:\\proj\\obj"),
            ("Debug", "C:\\proj\\bin\\Debug"),
            ("Release", "C:\\proj\\bin\\Release"),
            ("System Volume Information", "C:\\System Volume Information"),
            ("ProgramData", "C:\\ProgramData"),
            ("Windows", "C:\\Windows"),
            ("Program Files", "C:\\Program Files"),
            ("Program Files (x86)", "C:\\Program Files (x86)"),
        ];
        for (name, path) in ignored_cases {
            assert!(
                rules.is_ignored(name, Path::new(path), &home()),
                "expected `{name}` at `{path}` to be ignored by defaults"
            );
        }

        let kept_cases = [
            ("Documents", "C:\\Users\\dabin\\Documents"),
            ("report.pdf", "C:\\Users\\dabin\\Documents\\report.pdf"),
            (".config", "C:\\Users\\dabin\\.config"),
            (
                "tc-windows",
                "C:\\Users\\dabin\\development\\YAL\\crates\\tc-windows",
            ),
            ("build.rs", "C:\\Users\\dabin\\development\\YAL\\build.rs"),
            (
                "distance.rs",
                "C:\\Users\\dabin\\development\\YAL\\distance.rs",
            ),
            ("object.rs", "C:\\Users\\dabin\\development\\YAL\\object.rs"),
            (
                "targets.json",
                "C:\\Users\\dabin\\development\\YAL\\targets.json",
            ),
        ];
        for (name, path) in kept_cases {
            assert!(
                !rules.is_ignored(name, Path::new(path), &home()),
                "expected `{name}` at `{path}` not to be ignored by defaults"
            );
        }
    }

    #[test]
    fn glob_matches_avoids_exponential_backtracking_and_preserves_class_edge_cases() {
        let non_matching_path = format!("/a/a/b/b/c/c/d/d/{}", "x".repeat(43));
        assert_eq!(non_matching_path.len(), 60);

        let started = std::time::Instant::now();
        assert!(!glob_matches("**/a/**/b/**/c/**/d/**z", &non_matching_path));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(5),
            "pathological multi-star glob took {:?}",
            started.elapsed()
        );

        let repeated_a = "a".repeat(60);
        let started = std::time::Instant::now();
        assert!(!glob_matches("********z", &repeated_a));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(5),
            "collapsed star glob took {:?}",
            started.elapsed()
        );

        assert!(glob_matches(
            "**/a/**/b/**/c/**/d/**z",
            &format!("{non_matching_path}z")
        ));
        assert!(glob_matches("********z", &format!("{repeated_a}z")));

        // Character classes and literal bracket edge cases.
        assert!(glob_matches("file[a-z].txt", "filem.txt"));
        assert!(!glob_matches("file[a-z].txt", "file5.txt"));
        assert!(glob_matches("file[!0-9].txt", "filex.txt"));
        assert!(!glob_matches("file[!0-9].txt", "file7.txt"));
        assert!(glob_matches("a[a-]b", "aab"));
        assert!(glob_matches("a[a-]b", "a-b"));
        assert!(!glob_matches("a[a-]b", "acb"));
        assert!(glob_matches("a[]b", "a[]b"));
        assert!(!glob_matches("a[]b", "axb"));
        assert!(glob_matches("a[b", "a[b"));
        assert!(!glob_matches("a[b", "ab"));
    }

    #[test]
    fn compiled_ignore_rules_preserve_edge_cases_and_equality() {
        let home = home();
        let rules = IgnoreRules::with_user_patterns(vec![
            IgnorePattern::parse("   "),
            IgnorePattern::exact(""),
            IgnorePattern::exact("Café"),
            IgnorePattern::parse("~/Movies"),
            IgnorePattern::parse("a[b"),
            IgnorePattern::parse("a[]b"),
        ]);

        // Empty/whitespace rules never match arbitrary files.
        assert!(!rules.is_ignored(
            "notes.txt",
            &home.join("Documents").join("notes.txt"),
            &home
        ));

        // Non-ASCII Unicode case folding matches str::to_lowercase().
        assert!(rules.is_ignored("café", &home.join("café"), &home));
        assert!(rules.is_ignored("CAFÉ", &home.join("CAFÉ"), &home));

        // Tilde path rule matches inside home and does not match outside home.
        assert!(rules.is_ignored("clip.mp4", &home.join("Movies").join("clip.mp4"), &home));
        assert!(!rules.is_ignored("clip.mp4", Path::new("D:\\Backup\\Movies\\clip.mp4"), &home));

        // Malformed glob brackets stay literal characters.
        assert!(rules.is_ignored("a[b", &home.join("a[b"), &home));
        assert!(!rules.is_ignored("ab", &home.join("ab"), &home));
        assert!(rules.is_ignored("a[]b", &home.join("a[]b"), &home));
        assert!(!rules.is_ignored("axb", &home.join("axb"), &home));

        // PartialEq / Eq compares patterns as before.
        let mut copy = rules.clone();
        assert_eq!(rules, copy);
        copy.remove("node_modules");
        assert_ne!(rules, copy);
        assert!(!copy.is_ignored("node_modules", &home.join("node_modules"), &home));
        copy.restore_defaults();
        assert!(copy.is_ignored("node_modules", &home.join("node_modules"), &home));
        assert!(copy.is_ignored("café", &home.join("café"), &home));
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        fn arb_glob_text() -> impl Strategy<Value = String> {
            prop_oneof![
                3 => prop::collection::vec(
                    prop_oneof![
                        Just("*"),
                        Just("**"),
                        Just("?"),
                        Just("[a-z]"),
                        Just("[!a-z]"),
                        Just("[0-9]"),
                        Just("[!]"),
                        Just("[]"),
                        Just("["),
                        Just("]"),
                        Just("-"),
                        Just("/"),
                        Just("\\"),
                        Just("~"),
                        Just("~/"),
                        Just("a"),
                        Just("b"),
                        Just("."),
                        Just("é"),
                        Just("日"),
                        Just("🚀"),
                        Just(" "),
                    ],
                    0..=16
                ).prop_map(|parts| parts.concat()),
                1 => (2usize..=12).prop_map(|k| format!("{}b", "a*".repeat(k))),
                1 => any::<String>().prop_map(|s| s.chars().take(32).collect()),
            ]
        }

        fn arb_candidate_name() -> impl Strategy<Value = String> {
            prop_oneof![
                2 => "[a-zA-Z0-9._ -]{0,20}",
                1 => (1usize..=64).prop_map(|n| format!("{}c", "a".repeat(n))),
                1 => any::<String>().prop_map(|s| s.chars().take(32).collect()),
            ]
        }

        fn arb_exact_name() -> impl Strategy<Value = String> {
            prop_oneof![
                2 => "[a-zA-Z0-9._-]{1,20}",
                1 => prop::collection::vec(
                    prop_oneof![
                        Just("a"),
                        Just("A"),
                        Just("é"),
                        Just("É"),
                        Just("日"),
                        Just("🚀"),
                        Just("_"),
                        Just("."),
                    ],
                    1..=10
                ).prop_map(|parts| parts.concat()),
            ]
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                failure_persistence: None,
                cases: 384,
                ..ProptestConfig::default()
            })]

            #[test]
            fn prop_glob_and_ignore_pattern_adversarial_fast_no_panic(
                pattern_text in arb_glob_text(),
                name in arb_candidate_name(),
                subdir in arb_candidate_name(),
            ) {
                let home = PathBuf::from("C:\\Users\\dabin");
                let path = home.join(&subdir).join(&name);

                let started = std::time::Instant::now();
                let _ = glob_matches(&pattern_text, &name);
                let pattern = IgnorePattern::parse(&pattern_text);
                let matched = pattern.matches(&name, &path, &home);
                let elapsed = started.elapsed();
                prop_assert!(
                    elapsed < std::time::Duration::from_millis(50),
                    "glob/pattern matching took too long ({:?}) for pattern `{:?}` on `{:?}`",
                    elapsed,
                    pattern_text,
                    name
                );

                if pattern_text.trim().is_empty() {
                    prop_assert!(!matched, "empty/whitespace pattern must never match");
                }
            }

            #[test]
            fn prop_ignore_pattern_exact_matches_case_folded_name(
                name in arb_exact_name(),
                subdir in "[a-zA-Z0-9_-]{1,8}",
            ) {
                let home = PathBuf::from("C:\\Users\\dabin");
                let path = home.join(&subdir).join(&name);
                let pattern = IgnorePattern::exact(&name);
                let with_suffix = format!("{name}_suffix");
                prop_assert_eq!(pattern.kind, IgnorePatternKind::Exact);
                prop_assert!(pattern.matches(&name, &path, &home));
                prop_assert!(pattern.matches(&name.to_lowercase(), &path, &home));
                prop_assert!(!pattern.matches(&with_suffix, &path, &home));
            }

            #[test]
            fn prop_ignore_rules_matches_per_pattern_equivalence(
                raw_rules in prop::collection::vec(
                    (any::<bool>(), arb_glob_text()),
                    0..=16
                ),
                include_defaults in any::<bool>(),
                in_home in any::<bool>(),
                name in arb_candidate_name(),
                subdir in arb_candidate_name(),
            ) {
                let home = PathBuf::from("C:\\Users\\dabin");
                let path = if in_home {
                    home.join(&subdir).join(&name)
                } else {
                    PathBuf::from("D:\\External").join(&subdir).join(&name)
                };

                let user_patterns: Vec<IgnorePattern> = raw_rules
                    .into_iter()
                    .map(|(is_exact, text)| {
                        if is_exact {
                            IgnorePattern::exact(&text)
                        } else {
                            IgnorePattern::parse(&text)
                        }
                    })
                    .collect();

                let rules = if include_defaults {
                    IgnoreRules::with_user_patterns(user_patterns)
                } else {
                    IgnoreRules::from_patterns(user_patterns)
                };

                let expected = rules
                    .patterns()
                    .iter()
                    .any(|pattern| pattern.matches(&name, &path, &home));
                let actual = rules.is_ignored(&name, &path, &home);
                prop_assert_eq!(
                    actual,
                    expected,
                    "compiled IgnoreRules diverged from per-pattern matching for name={:?}, path={:?}",
                    name,
                    path
                );
            }
        }
    }
}
