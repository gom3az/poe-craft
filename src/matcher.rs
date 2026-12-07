//! Regex and socket matching engine for parsed Path of Exile items.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::parser::{CurrencyKind, ParsedItem};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    #[default]
    Mods,
    Full,
    Advanced,
}

impl MatchMode {
    pub const ALL: &'static [MatchMode] = &[MatchMode::Mods, MatchMode::Full, MatchMode::Advanced];

    pub fn as_str(self) -> &'static str {
        match self {
            MatchMode::Mods => "mods",
            MatchMode::Full => "full",
            MatchMode::Advanced => "advanced",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "mods" => Some(MatchMode::Mods),
            "full" => Some(MatchMode::Full),
            "advanced" => Some(MatchMode::Advanced),
            _ => None,
        }
    }
}

static CHROM_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(\d*)\s*([RGBWA])").expect("valid chrom re"));
static FUSE_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^([2-6])L?$").expect("valid fuse re"));
static JEWEL_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^([1-6])S?$").expect("valid jewel re"));
static WS_COMMA_PLUS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\s,+]+").expect("valid sep re"));

pub fn parse_jeweller_spec(spec: &str) -> Result<usize, String> {
    let raw = spec.trim();
    let caps = JEWEL_TOKEN_RE.captures(raw).ok_or_else(|| {
        format!("Invalid socket count target {spec:?} (expected 1S..6S, e.g. 6S or 4S)")
    })?;
    caps.get(1)
        .unwrap()
        .as_str()
        .parse::<usize>()
        .map_err(|_| format!("Invalid socket count target {spec:?}"))
}

pub fn parse_chromatic_spec(spec: &str) -> Result<Vec<HashMap<String, usize>>, String> {
    let raw = spec.trim();
    if raw.is_empty() {
        return Err("Chromatic spec cannot be empty (example: 4R 2G)".into());
    }
    let mut alternatives = Vec::new();
    for part in raw.split('|') {
        let cleaned = WS_COMMA_PLUS_RE.replace_all(part.trim(), "");
        if cleaned.is_empty() {
            return Err("Empty alternative in chromatic spec (example: 4R 2G | 3R 3G)".into());
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut pos = 0usize;
        for caps in CHROM_TOKEN_RE.captures_iter(&cleaned) {
            let full = caps.get(0).unwrap();
            if full.start() != pos {
                return Err(format!(
                    "Invalid chromatic token near {:?} (use R/G/B/W/A, e.g. 4R 2G)",
                    &cleaned[pos..]
                ));
            }
            let num_s = caps.get(1).unwrap().as_str();
            let col = caps.get(2).unwrap().as_str().to_ascii_uppercase();
            let n: usize = if num_s.is_empty() {
                1
            } else {
                num_s
                    .parse()
                    .map_err(|_| format!("Invalid chromatic count in {part:?}"))?
            };
            if n == 0 {
                return Err(format!("Socket count must be >= 1 in {part:?}"));
            }
            *counts.entry(col).or_insert(0) += n;
            pos = full.end();
        }
        if pos != cleaned.len() || counts.is_empty() {
            return Err(format!(
                "Invalid chromatic spec {part:?} (use R/G/B/W/A, e.g. 4R 2G or 3B 1G)"
            ));
        }
        if counts.values().sum::<usize>() > 6 {
            return Err(format!(
                "Chromatic spec {part:?} requests more than 6 sockets"
            ));
        }
        alternatives.push(counts);
    }
    Ok(alternatives)
}

pub fn parse_fusing_spec(spec: &str) -> Result<Vec<Vec<usize>>, String> {
    let raw = spec.trim();
    if raw.is_empty() {
        return Err("Fusing spec cannot be empty (example: 6L or 5L)".into());
    }
    let mut alternatives = Vec::new();
    for part in raw.split('|') {
        let tokens: Vec<&str> = WS_COMMA_PLUS_RE
            .split(part.trim())
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            return Err("Empty alternative in fusing spec (example: 6L or 5L | 4L 2L)".into());
        }
        let mut groups = Vec::new();
        for tok in tokens {
            let caps = FUSE_TOKEN_RE.captures(tok).ok_or_else(|| {
                format!("Invalid link target {tok:?} (expected 2L..6L, e.g. 6L or 4L 2L)")
            })?;
            let n: usize = caps.get(1).unwrap().as_str().parse().unwrap();
            groups.push(n);
        }
        if groups.iter().sum::<usize>() > 6 {
            return Err(format!("Fusing spec {part:?} requests more than 6 sockets"));
        }
        groups.sort_unstable_by(|a, b| b.cmp(a));
        alternatives.push(groups);
    }
    Ok(alternatives)
}

fn normalize_python_regex_escapes(pattern: &str) -> String {
    // Python uses `\Z` for end-of-string; Rust `regex` uses `\z`.
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek().copied() {
                Some('Z') => {
                    chars.next();
                    out.push_str("\\z");
                }
                Some(next) => {
                    chars.next();
                    out.push('\\');
                    out.push(next);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn compile_regex(pattern: &str, case_sensitive: bool) -> Result<Regex, String> {
    let norm = normalize_python_regex_escapes(pattern);
    RegexBuilder::new(&norm)
        .multi_line(true)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|e| e.to_string())
}

/// Parses Path of Exile stash / `poe.re/items` quoted search expressions such as:
/// - `"^y"` or `"^y|^y"`
/// - `"3[05]%.*movement" "!reflect"`
/// - `!"reflect" "quantity: \+([89]\d|1\d\d)%"`
///
/// Unquoted patterns (ordinary regexes) are returned untouched.
pub fn parse_poe_re_query(pattern: &str) -> (String, Vec<String>, Vec<String>) {
    let trimmed = pattern.trim();
    if !(trimmed.starts_with('"') || trimmed.starts_with("!\"")) || !trimmed.ends_with('"') {
        return (pattern.to_string(), Vec::new(), Vec::new());
    }

    let mut includes: Vec<String> = Vec::new();
    let mut excludes: Vec<String> = Vec::new();
    let mut chars = trimmed.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        let mut neg = false;
        if ch == '!' {
            neg = true;
            chars.next();
        }
        if chars.peek() == Some(&'"') {
            chars.next(); // consume opening quote
            let mut tok = String::new();
            let mut closed = false;
            for c in chars.by_ref() {
                if c == '"' {
                    closed = true;
                    break;
                }
                tok.push(c);
            }
            if !closed {
                return (pattern.to_string(), Vec::new(), Vec::new());
            }
            let body = tok.trim();
            if body.is_empty() {
                continue;
            }
            if let Some(rest) = body.strip_prefix('!') {
                let r = rest.trim();
                if !r.is_empty() {
                    excludes.push(r.to_string());
                }
            } else if neg {
                excludes.push(body.to_string());
            } else {
                includes.push(body.to_string());
            }
        } else {
            // Unquoted token alongside quoted terms (e.g. `!reflect "^y"`)
            let mut tok = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                if c == '"' {
                    return (pattern.to_string(), Vec::new(), Vec::new());
                }
                tok.push(c);
                chars.next();
            }
            let body = tok.trim();
            if !body.is_empty() {
                if neg {
                    excludes.push(body.to_string());
                } else {
                    includes.push(body.to_string());
                }
            }
        }
    }

    if includes.is_empty() && excludes.is_empty() {
        return (pattern.to_string(), Vec::new(), Vec::new());
    }
    if includes.is_empty() {
        return (".*".to_string(), Vec::new(), excludes);
    }
    let primary = includes.remove(0);
    (primary, includes, excludes)
}

#[derive(Debug, Clone)]
pub struct MatchRule {
    pub pattern: String,
    pub mode: MatchMode,
    pub and_patterns: Vec<String>,
    pub exclude_patterns: Vec<String>,
    pub case_sensitive: bool,
    pub include_fractured: bool,
    pub include_crafted: bool,
    pub exclude_all: bool,
    pub currency: CurrencyKind,
    primary_re: Option<Regex>,
    and_res: Vec<Regex>,
    exclude_res: Vec<(String, Regex)>,
    chrom_alts: Vec<HashMap<String, usize>>,
    fuse_alts: Vec<Vec<usize>>,
    jewel_min: usize,
}

impl MatchRule {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pattern: String,
        mode: MatchMode,
        and_patterns: Vec<String>,
        exclude_patterns: Vec<String>,
        case_sensitive: bool,
        include_fractured: bool,
        include_crafted: bool,
        currency: CurrencyKind,
    ) -> Result<Self, String> {
        let mut rule = Self {
            pattern: pattern.clone(),
            mode,
            and_patterns: and_patterns.clone(),
            exclude_patterns: exclude_patterns.clone(),
            case_sensitive,
            include_fractured,
            include_crafted,
            exclude_all: false,
            currency,
            primary_re: None,
            and_res: Vec::new(),
            exclude_res: Vec::new(),
            chrom_alts: Vec::new(),
            fuse_alts: Vec::new(),
            jewel_min: 0,
        };

        match currency {
            CurrencyKind::Chromatic => {
                rule.chrom_alts = parse_chromatic_spec(&pattern)?;
                return Ok(rule);
            }
            CurrencyKind::Fusing => {
                rule.fuse_alts = parse_fusing_spec(&pattern)?;
                return Ok(rule);
            }
            CurrencyKind::Jeweller => {
                rule.jewel_min = parse_jeweller_spec(&pattern)?;
                return Ok(rule);
            }
            _ => {}
        }

        let (eff_primary, extra_ands, extra_excludes) = if mode != MatchMode::Advanced {
            parse_poe_re_query(&pattern)
        } else {
            (pattern.clone(), Vec::new(), Vec::new())
        };

        rule.primary_re = Some(compile_regex(&eff_primary, case_sensitive)?);
        for p in and_patterns.iter().chain(extra_ands.iter()) {
            rule.and_res.push(compile_regex(p, case_sensitive)?);
        }
        for p in exclude_patterns.iter().chain(extra_excludes.iter()) {
            rule.exclude_res
                .push((p.clone(), compile_regex(p, case_sensitive)?));
        }
        Ok(rule)
    }

    pub fn simple(
        pattern: impl Into<String>,
        mode: MatchMode,
        currency: CurrencyKind,
    ) -> Result<Self, String> {
        Self::new(
            pattern.into(),
            mode,
            Vec::new(),
            Vec::new(),
            false,
            false,
            false,
            currency,
        )
    }

    /// Build a map-rolling rule from concept-grouped `wanted` and `unwanted` patterns.
    /// `unwanted_mode` = `"and"` rejects only if ALL unwanted patterns match; `"or"` (default) rejects if ANY matches.
    /// `wanted_mode` = `"or"` requires ANY wanted pattern to match; `"and"` (default) requires ALL.
    pub fn for_map_mods_with_modes(
        wanted: Vec<String>,
        unwanted: Vec<String>,
        unwanted_mode: &str,
        wanted_mode: &str,
        currency: CurrencyKind,
    ) -> Result<Self, String> {
        let mut rule = Self::for_map_mods(wanted, unwanted, wanted_mode, currency)?;
        rule.exclude_all = unwanted_mode.eq_ignore_ascii_case("and");
        Ok(rule)
    }

    /// Build a map-rolling rule from concept-grouped `wanted` patterns and `unwanted` excludes.
    /// `wanted_mode` = `"or"` requires ANY wanted pattern to match; `"and"` (default) requires ALL.
    pub fn for_map_mods(
        wanted: Vec<String>,
        unwanted: Vec<String>,
        wanted_mode: &str,
        currency: CurrencyKind,
    ) -> Result<Self, String> {
        let (pattern, and_patterns) = if wanted_mode.eq_ignore_ascii_case("or") && !wanted.is_empty() {
            (format!("(?:{})", wanted.join("|")), Vec::new())
        } else {
            (".*".to_string(), wanted)
        };
        Self::new(
            pattern,
            MatchMode::Mods,
            and_patterns,
            unwanted,
            false,
            false,
            false,
            currency,
        )
    }

    pub fn is_socket_rule(&self) -> bool {
        self.currency.is_socket()
    }

    pub fn needs_advanced_copy(&self) -> bool {
        !self.is_socket_rule() && self.mode == MatchMode::Advanced
    }

    pub fn required_sockets(&self) -> usize {
        match self.currency {
            CurrencyKind::Chromatic => self
                .chrom_alts
                .iter()
                .map(|alt| alt.values().sum::<usize>())
                .min()
                .unwrap_or(0),
            CurrencyKind::Fusing => self
                .fuse_alts
                .iter()
                .map(|alt| alt.iter().sum::<usize>())
                .min()
                .unwrap_or(0),
            _ => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MatchResult {
    pub matched: bool,
    pub target_text: String,
    pub matched_lines: Vec<String>,
    pub excluded_by: Option<String>,
}

pub fn extract_target_text(
    item: &ParsedItem,
    mode: MatchMode,
    include_fractured: bool,
    include_crafted: bool,
) -> String {
    match mode {
        MatchMode::Full => item.raw_text.clone(),
        MatchMode::Advanced => {
            let mut lines = Vec::new();
            if include_fractured {
                lines.extend(item.fractured_advanced_lines.iter().cloned());
            }
            lines.extend(item.explicit_advanced_lines.iter().cloned());
            if include_crafted {
                lines.extend(item.crafted_advanced_lines.iter().cloned());
            }
            lines.join("\n")
        }
        MatchMode::Mods => {
            let mut lines = Vec::new();
            if include_fractured {
                lines.extend(item.fractured_lines.iter().cloned());
            }
            lines.extend(item.explicit_lines.iter().cloned());
            if include_crafted {
                lines.extend(item.crafted_lines.iter().cloned());
            }
            lines.join("\n")
        }
    }
}

fn matching_lines(text: &str, re: &Regex) -> Vec<String> {
    let mut hits = Vec::new();
    for m in re.find_iter(text) {
        let line_start = text[..m.start()].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = text[m.end()..]
            .find('\n')
            .map(|i| m.end() + i)
            .unwrap_or(text.len());
        let snippet = text[line_start..line_end].trim().to_string();
        if !snippet.is_empty() && !hits.contains(&snippet) {
            hits.push(snippet);
        }
    }
    hits
}

pub fn evaluate(item: &ParsedItem, rule: &MatchRule) -> MatchResult {
    match rule.currency {
        CurrencyKind::Chromatic => {
            let summary = item.sockets_summary();
            let counts = item.socket_counts();
            for alt in &rule.chrom_alts {
                if alt
                    .iter()
                    .all(|(col, &need)| counts.get(col).copied().unwrap_or(0) >= need)
                {
                    return MatchResult {
                        matched: true,
                        target_text: summary.clone(),
                        matched_lines: vec![summary],
                        excluded_by: None,
                    };
                }
            }
            return MatchResult {
                matched: false,
                target_text: summary,
                matched_lines: Vec::new(),
                excluded_by: None,
            };
        }
        CurrencyKind::Fusing => {
            let summary = item.sockets_summary();
            let avail = item.link_sizes();
            // Never roll over a 6-link!
            if item.max_link() >= 6 {
                return MatchResult {
                    matched: true,
                    target_text: summary.clone(),
                    matched_lines: vec![summary],
                    excluded_by: None,
                };
            }
            for reqs in &rule.fuse_alts {
                if avail.len() >= reqs.len() && reqs.iter().enumerate().all(|(i, &r)| avail[i] >= r)
                {
                    return MatchResult {
                        matched: true,
                        target_text: summary.clone(),
                        matched_lines: vec![summary],
                        excluded_by: None,
                    };
                }
            }
            return MatchResult {
                matched: false,
                target_text: summary,
                matched_lines: Vec::new(),
                excluded_by: None,
            };
        }
        CurrencyKind::Jeweller => {
            let summary = item.sockets_summary();
            if item.socket_count() >= rule.jewel_min || item.socket_count() >= 6 {
                return MatchResult {
                    matched: true,
                    target_text: summary.clone(),
                    matched_lines: vec![summary],
                    excluded_by: None,
                };
            }
            return MatchResult {
                matched: false,
                target_text: summary,
                matched_lines: Vec::new(),
                excluded_by: None,
            };
        }
        _ => {}
    }

    let target = extract_target_text(
        item,
        rule.mode,
        rule.include_fractured,
        rule.include_crafted,
    );

    if rule.exclude_all {
        if !rule.exclude_res.is_empty()
            && rule.exclude_res.iter().all(|(_, ex_re)| ex_re.is_match(&target))
        {
            return MatchResult {
                matched: false,
                target_text: target,
                matched_lines: Vec::new(),
                excluded_by: Some(
                    rule.exclude_res
                        .iter()
                        .map(|(p, _)| p.as_str())
                        .collect::<Vec<_>>()
                        .join(" AND "),
                ),
            };
        }
    } else {
        for (pat, ex_re) in &rule.exclude_res {
            if ex_re.is_match(&target) {
                return MatchResult {
                    matched: false,
                    target_text: target,
                    matched_lines: Vec::new(),
                    excluded_by: Some(pat.clone()),
                };
            }
        }
    }

    let primary_re = rule.primary_re.as_ref().expect("primary regex compiled");
    if !primary_re.is_match(&target) {
        return MatchResult {
            matched: false,
            target_text: target,
            matched_lines: Vec::new(),
            excluded_by: None,
        };
    }

    let mut matched_lines = matching_lines(&target, primary_re);
    for and_re in &rule.and_res {
        if !and_re.is_match(&target) {
            return MatchResult {
                matched: false,
                target_text: target,
                matched_lines: Vec::new(),
                excluded_by: None,
            };
        }
        for line in matching_lines(&target, and_re) {
            if !matched_lines.contains(&line) {
                matched_lines.push(line);
            }
        }
    }

    MatchResult {
        matched: true,
        target_text: target,
        matched_lines,
        excluded_by: None,
    }
}
