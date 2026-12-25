//! Local Obsidian vault integration: discovers vaults from Obsidian's own config,
//! indexes Markdown notes, tags and wikilinks for the graph view, searches full text,
//! reads/edits/creates notes safely within the chosen vault folder, and opens notes in Obsidian.
//! Strictly local: zero network calls.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::WebviewWindow;

use crate::picker::{self, Pick};

const MAX_NOTES: usize = 2_000;
const MAX_DEPTH: usize = 12;
const MAX_NOTE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SEARCH_HITS: usize = 60;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObsidianVault {
    pub id: String,
    pub name: String,
    pub path: String,
    pub open: bool,
    pub detected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObsidianNoteMeta {
    pub path: String,
    pub title: String,
    pub folder: String,
    pub modified: u64,
    pub tags: Vec<String>,
    pub links: Vec<String>,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObsidianGraphEdge {
    pub source: String,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsidianIndex {
    pub vault: String,
    pub notes: Vec<ObsidianNoteMeta>,
    pub edges: Vec<ObsidianGraphEdge>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsidianNoteContent {
    pub path: String,
    pub title: String,
    pub content: String,
    pub modified: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObsidianSearchHit {
    pub path: String,
    pub title: String,
    pub folder: String,
    pub snippet: String,
    pub score: u32,
}

#[derive(Deserialize)]
struct ObsidianConfigFile {
    #[serde(default)]
    vaults: HashMap<String, ObsidianConfigVault>,
}

#[derive(Deserialize)]
struct ObsidianConfigVault {
    path: String,
    #[serde(default)]
    ts: u64,
    #[serde(default)]
    open: bool,
}

fn obsidian_config_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("obsidian").join("obsidian.json"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|h| {
            PathBuf::from(h)
                .join("Library")
                .join("Application Support")
                .join("obsidian")
                .join("obsidian.json")
        })
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            let p = PathBuf::from(xdg).join("obsidian").join("obsidian.json");
            if p.exists() {
                return Some(p);
            }
        }
        std::env::var_os("HOME").map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("obsidian")
                .join("obsidian.json")
        })
    }
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Vault")
        .to_string()
}

fn canonical_key(path: &Path) -> String {
    let s = path.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        s.trim_start_matches(r"\\?\").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        s
    }
}

fn clean_display_path(path: &Path) -> String {
    let s = path.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        s.trim_start_matches(r"\\?\").to_string()
    }
    #[cfg(not(windows))]
    {
        s
    }
}

fn simple_hash_id(text: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("custom-{h:016x}")
}

fn discover_vaults_from_json(json_str: &str) -> Vec<(ObsidianVault, u64)> {
    let parsed: ObsidianConfigFile = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for (id, entry) in parsed.vaults {
        let p = PathBuf::from(&entry.path);
        if !p.is_dir() {
            continue;
        }
        let canon = fs::canonicalize(&p).unwrap_or(p);
        out.push((
            ObsidianVault {
                id,
                name: folder_name(&canon),
                path: clean_display_path(&canon),
                open: entry.open,
                detected: true,
            },
            entry.ts,
        ));
    }
    out.sort_by(|a, b| {
        b.0.open
            .cmp(&a.0.open)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.name.to_lowercase().cmp(&b.0.name.to_lowercase()))
    });
    out
}

fn list_vaults_sync(custom_paths: Vec<String>) -> Vec<ObsidianVault> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();

    if let Some(cfg_path) = obsidian_config_path() {
        if let Ok(raw) = fs::read_to_string(&cfg_path) {
            for (vault, _) in discover_vaults_from_json(&raw) {
                let key = canonical_key(Path::new(&vault.path));
                if seen.insert(key) {
                    result.push(vault);
                }
            }
        }
    }

    for raw_path in custom_paths {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = PathBuf::from(trimmed);
        if !p.is_dir() {
            continue;
        }
        let canon = fs::canonicalize(&p).unwrap_or(p);
        let key = canonical_key(&canon);
        if seen.insert(key.clone()) {
            result.push(ObsidianVault {
                id: simple_hash_id(&key),
                name: folder_name(&canon),
                path: clean_display_path(&canon),
                open: false,
                detected: false,
            });
        }
    }

    result
}

fn modified_ms(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn validate_vault_dir(vault_path: &str) -> Result<PathBuf, String> {
    let trimmed = vault_path.trim();
    if trimmed.is_empty() {
        return Err("invalid-vault".into());
    }
    let p = PathBuf::from(trimmed);
    if !p.is_dir() {
        return Err("invalid-vault".into());
    }
    fs::canonicalize(&p).map_err(|_| "invalid-vault".into())
}

fn validate_rel_md_path(rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.starts_with('/') {
        return Err("invalid-path".into());
    }
    let p = PathBuf::from(&trimmed);
    let mut clean = PathBuf::new();
    let mut count = 0usize;
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| "invalid-path".to_string())?;
                if s.is_empty() || s.starts_with('.') {
                    return Err("invalid-path".into());
                }
                clean.push(seg);
                count += 1;
            }
            _ => return Err("invalid-path".into()),
        }
    }
    if count == 0 {
        return Err("invalid-path".into());
    }
    let is_md = clean
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("md"))
        .unwrap_or(false);
    if !is_md {
        return Err("invalid-path".into());
    }
    Ok(clean)
}

fn resolve_existing_note(vault_canon: &Path, rel_path: &str) -> Result<(PathBuf, String), String> {
    let rel = validate_rel_md_path(rel_path)?;
    let full = vault_canon.join(&rel);
    if !full.is_file() {
        return Err("not-found".into());
    }
    let full_canon = fs::canonicalize(&full).map_err(|_| "not-found".to_string())?;
    if !full_canon.starts_with(vault_canon) {
        return Err("invalid-path".into());
    }
    let posix = rel.to_string_lossy().replace('\\', "/");
    Ok((full_canon, posix))
}

fn resolve_writable_note(vault_canon: &Path, rel_path: &str) -> Result<(PathBuf, String), String> {
    let rel = validate_rel_md_path(rel_path)?;
    let full = vault_canon.join(&rel);
    // Verify the nearest existing ancestor stays strictly inside vault_canon (blocks symlink escapes).
    let mut ancestor = full.parent().ok_or_else(|| "invalid-path".to_string())?;
    while !ancestor.exists() {
        ancestor = ancestor.parent().ok_or_else(|| "invalid-path".to_string())?;
    }
    let anc_canon = fs::canonicalize(ancestor).map_err(|_| "invalid-path".to_string())?;
    if !anc_canon.starts_with(vault_canon) {
        return Err("invalid-path".into());
    }
    if full.exists() {
        let full_canon = fs::canonicalize(&full).map_err(|_| "invalid-path".to_string())?;
        if !full_canon.starts_with(vault_canon) {
            return Err("invalid-path".into());
        }
    }
    let posix = rel.to_string_lossy().replace('\\', "/");
    Ok((full, posix))
}

fn sanitize_note_title(title: &str) -> Result<String, String> {
    let cleaned = title.trim().trim_end_matches(".md").trim_end_matches(".MD").trim();
    if cleaned.is_empty() || cleaned.len() > 120 || cleaned.starts_with('.') {
        return Err("invalid-title".into());
    }
    if cleaned
        .chars()
        .any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control())
    {
        return Err("invalid-title".into());
    }
    Ok(cleaned.to_string())
}

fn is_ignored_dir(name: &str) -> bool {
    name.starts_with('.') || name.eq_ignore_ascii_case("node_modules")
}

fn collect_md_files(
    vault_canon: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(PathBuf, String, u64)>,
    truncated: &mut bool,
) {
    if depth > MAX_DEPTH || *truncated {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_NOTES {
            *truncated = true;
            return;
        }
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        // Skip symlinks to prevent cycles or vault escapes.
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = match entry.file_name().into_string() {
            Ok(n) => n,
            Err(_) => continue,
        };
        if meta.is_dir() {
            if !is_ignored_dir(&name) {
                collect_md_files(vault_canon, &path, depth + 1, out, truncated);
            }
        } else if meta.is_file()
            && meta.len() <= MAX_NOTE_BYTES
            && path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("md"))
                .unwrap_or(false)
        {
            if let Ok(rel) = path.strip_prefix(vault_canon) {
                let posix = rel.to_string_lossy().replace('\\', "/");
                out.push((path, posix, modified_ms(&meta)));
            }
        }
    }
}

/// Splits optional YAML frontmatter (`--- ... ---`) from the Markdown body.
fn split_frontmatter(content: &str) -> (Option<&str>, &str) {
    let trimmed = content.strip_prefix('\u{feff}').unwrap_or(content);
    let after_open = if let Some(rest) = trimmed.strip_prefix("---\r\n") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("---\n") {
        rest
    } else {
        return (None, trimmed);
    };

    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        let stripped = line.trim_end_matches(&['\r', '\n'][..]);
        if stripped == "---" || stripped == "..." {
            let fm = &after_open[..offset];
            let body = &after_open[offset + line.len()..];
            return (Some(fm), body);
        }
        offset += line.len();
    }
    (None, trimmed)
}

fn push_unique(vec: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str) {
    let clean = raw.trim().trim_start_matches('#').trim();
    if clean.is_empty() || clean.len() > 64 {
        return;
    }
    let key = clean.to_lowercase();
    if seen.insert(key) {
        vec.push(clean.to_string());
    }
}

fn extract_frontmatter_tags(fm: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    let mut in_tags_list = false;
    for line in fm.lines() {
        let trimmed = line.trim();
        if in_tags_list {
            if let Some(item) = trimmed.strip_prefix("- ") {
                let cleaned = item.trim().trim_matches(&['"', '\''][..]);
                push_unique(out, seen, cleaned);
                continue;
            } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
                in_tags_list = false;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("tags:").or_else(|| trimmed.strip_prefix("tag:")) {
            let val = rest.trim();
            if val.is_empty() {
                in_tags_list = true;
            } else if val.starts_with('[') && val.ends_with(']') {
                for part in val[1..val.len() - 1].split(',') {
                    let cleaned = part.trim().trim_matches(&['"', '\''][..]);
                    push_unique(out, seen, cleaned);
                }
            } else {
                for part in val.split(|c: char| c == ',' || c.is_whitespace()) {
                    let cleaned = part.trim().trim_matches(&['"', '\''][..]);
                    push_unique(out, seen, cleaned);
                }
            }
        }
    }
}

fn is_tag_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '/')
}

fn extract_tags_links_excerpt(content: &str) -> (Vec<String>, Vec<String>, String) {
    let (fm, body) = split_frontmatter(content);
    let mut tags = Vec::new();
    let mut tag_seen = HashSet::new();
    if let Some(front) = fm {
        extract_frontmatter_tags(front, &mut tags, &mut tag_seen);
    }

    let mut raw_links: Vec<String> = Vec::new();
    let mut excerpt = String::new();
    let mut in_fence = false;

    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }

        if excerpt.is_empty() && !trimmed.is_empty() {
            let candidate = trimmed
                .trim_start_matches('#')
                .trim_start_matches('>')
                .trim_start_matches("- [ ]")
                .trim_start_matches("- [x]")
                .trim_start_matches("- [X]")
                .trim_start_matches("- ")
                .trim_start_matches("* ")
                .trim();
            if !candidate.is_empty() && !candidate.starts_with("---") && !candidate.starts_with("![") {
                let clean: String = candidate.chars().take(140).collect();
                excerpt = clean;
            }
        }

        // Parse inline code, [[wikilinks]], [md](links), and #tags without regex overhead.
        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut in_code = false;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                in_code = !in_code;
                i += 1;
                continue;
            }
            if in_code {
                i += 1;
                continue;
            }

            // [[wikilink]]
            if bytes[i] == b'[' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                let is_embed = i > 0 && bytes[i - 1] == b'!';
                if let Some(close_rel) = line[i + 2..].find("]]") {
                    let inner = &line[i + 2..i + 2 + close_rel];
                    let target = inner
                        .split('|')
                        .next()
                        .unwrap_or("")
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !target.is_empty() && (!is_embed || looks_like_md_or_note(target)) {
                        raw_links.push(target.to_string());
                    }
                    i += 2 + close_rel + 2;
                    continue;
                }
            }

            // Markdown link [label](target.md)
            if bytes[i] == b']' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                if let Some(close_rel) = line[i + 2..].find(')') {
                    let raw_target = line[i + 2..i + 2 + close_rel].trim();
                    let target = raw_target
                        .trim_matches(|c| c == '<' || c == '>')
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !target.is_empty()
                        && !target.contains("://")
                        && !target.starts_with("mailto:")
                        && target.to_lowercase().ends_with(".md")
                    {
                        raw_links.push(percent_decode_lossy(target));
                    }
                    i += 2 + close_rel + 1;
                    continue;
                }
            }

            // Inline #tag (preceded by start-of-line or whitespace, not heading `# `)
            if bytes[i] == b'#' {
                let prev_ok = i == 0
                    || line[..i]
                        .chars()
                        .next_back()
                        .map(|c| c.is_whitespace() || matches!(c, '(' | '[' | ',' | ';'))
                        .unwrap_or(true);
                if prev_ok {
                    let rest = &line[i + 1..];
                    let mut end = 0usize;
                    let mut has_alpha = false;
                    for ch in rest.chars() {
                        if is_tag_char(ch) {
                            if ch.is_alphabetic() {
                                has_alpha = true;
                            }
                            end += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    if end > 0 && has_alpha {
                        push_unique(&mut tags, &mut tag_seen, &rest[..end]);
                        i += 1 + end;
                        continue;
                    }
                }
            }

            let ch = line[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }

    (tags, raw_links, excerpt)
}

fn looks_like_md_or_note(target: &str) -> bool {
    let lower = target.to_lowercase();
    if lower.ends_with(".md") {
        return true;
    }
    // No extension or not an obvious media/image/pdf extension.
    let ext = Path::new(&lower).extension().and_then(|e| e.to_str());
    !matches!(
        ext,
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "svg"
                | "bmp"
                | "ico"
                | "pdf"
                | "mp3"
                | "wav"
                | "ogg"
                | "mp4"
                | "webm"
                | "mov"
                | "zip"
                | "canvas"
        )
    )
}

fn percent_decode_lossy(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn normalize_rel_join(base_folder: &str, rel_target: &str) -> String {
    let mut parts: Vec<&str> = if base_folder.is_empty() {
        Vec::new()
    } else {
        base_folder.split('/').filter(|s| !s.is_empty()).collect()
    };
    let normalized = rel_target.replace('\\', "/");
    for seg in normalized.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn resolve_link_target(
    raw: &str,
    from_folder: &str,
    by_rel_lower: &HashMap<String, String>,
    by_stem_lower: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let norm = raw.trim().replace('\\', "/");
    let norm = norm.trim_start_matches('/');
    if norm.is_empty() {
        return None;
    }

    // 1. Direct relative path (with or without .md)
    let lower = norm.to_lowercase();
    if let Some(hit) = by_rel_lower.get(&lower) {
        return Some(hit.clone());
    }
    if !lower.ends_with(".md") {
        if let Some(hit) = by_rel_lower.get(&format!("{lower}.md")) {
            return Some(hit.clone());
        }
    }

    // 2. Relative to current note's folder (e.g. ./foo.md or ../bar.md)
    let joined = normalize_rel_join(from_folder, norm);
    let joined_lower = joined.to_lowercase();
    if let Some(hit) = by_rel_lower.get(&joined_lower) {
        return Some(hit.clone());
    }
    if !joined_lower.ends_with(".md") {
        if let Some(hit) = by_rel_lower.get(&format!("{joined_lower}.md")) {
            return Some(hit.clone());
        }
    }

    // 3. Stem match (Obsidian shortest-path resolution: prefer same folder, then shortest path)
    let stem = lower
        .rsplit('/')
        .next()
        .unwrap_or(&lower)
        .strip_suffix(".md")
        .unwrap_or_else(|| lower.rsplit('/').next().unwrap_or(&lower));
    if let Some(candidates) = by_stem_lower.get(stem) {
        if candidates.len() == 1 {
            return Some(candidates[0].clone());
        }
        // Prefer same folder when multiple notes share a stem
        if !from_folder.is_empty() {
            let prefix = format!("{}/", from_folder.to_lowercase());
            if let Some(same) = candidates
                .iter()
                .find(|c| c.to_lowercase().starts_with(&prefix))
            {
                return Some(same.clone());
            }
        }
        return candidates.iter().min_by_key(|c| c.len()).cloned();
    }

    None
}

fn note_title_and_folder(rel_posix: &str) -> (String, String) {
    match rel_posix.rsplit_once('/') {
        Some((folder, file)) => {
            let title = file
                .strip_suffix(".md")
                .or_else(|| file.strip_suffix(".MD"))
                .unwrap_or(file);
            (title.to_string(), folder.to_string())
        }
        None => {
            let title = rel_posix
                .strip_suffix(".md")
                .or_else(|| rel_posix.strip_suffix(".MD"))
                .unwrap_or(rel_posix);
            (title.to_string(), String::new())
        }
    }
}

fn build_index_sync(vault_path: &str) -> Result<ObsidianIndex, String> {
    let vault_canon = validate_vault_dir(vault_path)?;
    let mut files = Vec::new();
    let mut truncated = false;
    collect_md_files(&vault_canon, &vault_canon, 0, &mut files, &mut truncated);

    let mut by_rel_lower: HashMap<String, String> = HashMap::with_capacity(files.len());
    let mut by_stem_lower: HashMap<String, Vec<String>> = HashMap::with_capacity(files.len());

    for (_, rel, _) in &files {
        let lower = rel.to_lowercase();
        by_rel_lower.insert(lower, rel.clone());
        let (title, _) = note_title_and_folder(rel);
        by_stem_lower
            .entry(title.to_lowercase())
            .or_default()
            .push(rel.clone());
    }

    let mut raw_notes: Vec<(ObsidianNoteMeta, Vec<String>)> = Vec::with_capacity(files.len());
    for (full_path, rel, modified) in files {
        let content = fs::read_to_string(&full_path).unwrap_or_default();
        let (title, folder) = note_title_and_folder(&rel);
        let (tags, raw_links, excerpt) = extract_tags_links_excerpt(&content);
        raw_notes.push((
            ObsidianNoteMeta {
                path: rel,
                title,
                folder,
                modified,
                tags,
                links: Vec::new(),
                excerpt,
            },
            raw_links,
        ));
    }

    let mut notes = Vec::with_capacity(raw_notes.len());
    let mut edges = Vec::new();
    let mut edge_seen = HashSet::new();

    for (mut meta, raw_links) in raw_notes {
        let mut link_seen = HashSet::new();
        for raw in raw_links {
            if let Some(target) = resolve_link_target(&raw, &meta.folder, &by_rel_lower, &by_stem_lower)
            {
                if target == meta.path {
                    continue;
                }
                if link_seen.insert(target.clone()) {
                    meta.links.push(target.clone());
                }
                if edge_seen.insert((meta.path.clone(), target.clone())) {
                    edges.push(ObsidianGraphEdge {
                        source: meta.path.clone(),
                        target,
                    });
                }
            }
        }
        notes.push(meta);
    }

    notes.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });

    Ok(ObsidianIndex {
        vault: clean_display_path(&vault_canon),
        notes,
        edges,
        truncated,
    })
}

fn read_note_sync(vault_path: &str, rel_path: &str) -> Result<ObsidianNoteContent, String> {
    let vault_canon = validate_vault_dir(vault_path)?;
    let (full, posix) = resolve_existing_note(&vault_canon, rel_path)?;
    let meta = fs::metadata(&full).map_err(|_| "not-found".to_string())?;
    if meta.len() > MAX_NOTE_BYTES {
        return Err("too-large".into());
    }
    let content = fs::read_to_string(&full).map_err(|_| "io-error".to_string())?;
    let (title, _) = note_title_and_folder(&posix);
    Ok(ObsidianNoteContent {
        path: posix,
        title,
        content,
        modified: modified_ms(&meta),
    })
}

fn write_note_sync(
    vault_path: &str,
    rel_path: &str,
    content: &str,
    expected_modified: Option<u64>,
) -> Result<ObsidianNoteContent, String> {
    if content.len() as u64 > MAX_NOTE_BYTES {
        return Err("too-large".into());
    }
    let vault_canon = validate_vault_dir(vault_path)?;
    let (full, posix) = resolve_writable_note(&vault_canon, rel_path)?;

    if let Some(expected) = expected_modified {
        if let Ok(meta) = fs::metadata(&full) {
            let current = modified_ms(&meta);
            if current.abs_diff(expected) > 2_000 {
                return Err("conflict".into());
            }
        }
    }

    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|_| "io-error".to_string())?;
    }
    fs::write(&full, content.as_bytes()).map_err(|_| "io-error".to_string())?;

    let meta = fs::metadata(&full).map_err(|_| "io-error".to_string())?;
    let (title, _) = note_title_and_folder(&posix);
    Ok(ObsidianNoteContent {
        path: posix,
        title,
        content: content.to_string(),
        modified: modified_ms(&meta),
    })
}

fn create_note_sync(
    vault_path: &str,
    title: &str,
    folder: Option<&str>,
    initial_content: Option<&str>,
) -> Result<ObsidianNoteContent, String> {
    let vault_canon = validate_vault_dir(vault_path)?;
    let safe_title = sanitize_note_title(title)?;
    let rel = match folder.map(str::trim).filter(|f| !f.is_empty()) {
        Some(f) => format!("{}/{safe_title}.md", f.trim_matches(&['/', '\\'][..])),
        None => format!("{safe_title}.md"),
    };
    let (full, posix) = resolve_writable_note(&vault_canon, &rel)?;
    if full.exists() {
        return Err("exists".into());
    }
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|_| "io-error".to_string())?;
    }
    let body = initial_content
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("# {safe_title}\n\n"));
    fs::write(&full, body.as_bytes()).map_err(|_| "io-error".to_string())?;
    let meta = fs::metadata(&full).map_err(|_| "io-error".to_string())?;
    Ok(ObsidianNoteContent {
        path: posix,
        title: safe_title,
        content: body,
        modified: modified_ms(&meta),
    })
}

fn delete_note_sync(vault_path: &str, rel_path: &str) -> Result<(), String> {
    let vault_canon = validate_vault_dir(vault_path)?;
    let (full, posix) = resolve_existing_note(&vault_canon, rel_path)?;
    // Follow Obsidian's own `.trash` folder convention so accidental deletes remain recoverable.
    let trash_dir = vault_canon.join(".trash");
    if fs::create_dir_all(&trash_dir).is_ok() {
        let base_name = posix.rsplit('/').next().unwrap_or("note.md");
        let mut dest = trash_dir.join(base_name);
        if dest.exists() {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let stem = base_name.strip_suffix(".md").unwrap_or(base_name);
            dest = trash_dir.join(format!("{stem}-{stamp}.md"));
        }
        if fs::rename(&full, &dest).is_ok() {
            return Ok(());
        }
    }
    fs::remove_file(&full).map_err(|_| "io-error".to_string())
}

fn search_vault_sync(vault_path: &str, query: &str) -> Result<Vec<ObsidianSearchHit>, String> {
    let vault_canon = validate_vault_dir(vault_path)?;
    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return Ok(Vec::new());
    }

    let mut files = Vec::new();
    let mut truncated = false;
    collect_md_files(&vault_canon, &vault_canon, 0, &mut files, &mut truncated);

    let mut hits = Vec::new();
    for (full_path, rel, _) in files {
        let content = match fs::read_to_string(&full_path) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let (title, folder) = note_title_and_folder(&rel);
        let title_lower = title.to_lowercase();
        let path_lower = rel.to_lowercase();
        let content_lower = content.to_lowercase();

        let all_match = words
            .iter()
            .all(|w| title_lower.contains(w) || path_lower.contains(w) || content_lower.contains(w));
        if !all_match {
            continue;
        }

        let mut score = 10u32;
        if title_lower == words.join(" ") {
            score += 100;
        } else if words.iter().all(|w| title_lower.contains(w)) {
            score += 60;
            if title_lower.starts_with(&words[0]) {
                score += 20;
            }
        } else if words.iter().any(|w| title_lower.contains(w)) {
            score += 30;
        }

        let snippet = content
            .lines()
            .find(|line| {
                let l = line.to_lowercase();
                words.iter().any(|w| l.contains(w))
            })
            .map(|l| l.trim().chars().take(160).collect::<String>())
            .unwrap_or_default();

        hits.push(ObsidianSearchHit {
            path: rel,
            title,
            folder,
            snippet,
            score,
        });
    }

    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    hits.truncate(MAX_SEARCH_HITS);
    Ok(hits)
}

fn percent_encode_uri_param(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn build_obsidian_uri(vault_name: &str, rel_path: Option<&str>) -> Result<String, String> {
    let v = vault_name.trim();
    if v.is_empty() || v.chars().any(|c| c.is_control()) {
        return Err("invalid-vault".into());
    }
    let mut uri = format!("obsidian://open?vault={}", percent_encode_uri_param(v));
    if let Some(rel) = rel_path.map(str::trim).filter(|s| !s.is_empty()) {
        let clean = validate_rel_md_path(rel)?;
        let posix = clean.to_string_lossy().replace('\\', "/");
        uri.push_str("&file=");
        uri.push_str(&percent_encode_uri_param(&posix));
    }
    Ok(uri)
}

#[tauri::command]
pub async fn obsidian_vaults(custom_paths: Vec<String>) -> Vec<ObsidianVault> {
    tauri::async_runtime::spawn_blocking(move || list_vaults_sync(custom_paths))
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub async fn obsidian_pick_vault(window: WebviewWindow) -> Option<ObsidianVault> {
    let chosen = picker::pick(Pick::Folder, &window).await?;
    let p = PathBuf::from(&chosen);
    if !p.is_dir() {
        return None;
    }
    let canon = fs::canonicalize(&p).unwrap_or(p);
    let key = canonical_key(&canon);
    Some(ObsidianVault {
        id: simple_hash_id(&key),
        name: folder_name(&canon),
        path: clean_display_path(&canon),
        open: false,
        detected: false,
    })
}

#[tauri::command]
pub async fn obsidian_index(vault_path: String) -> Result<ObsidianIndex, String> {
    tauri::async_runtime::spawn_blocking(move || build_index_sync(&vault_path))
        .await
        .map_err(|_| "io-error".to_string())?
}

#[tauri::command]
pub async fn obsidian_read_note(
    vault_path: String,
    rel_path: String,
) -> Result<ObsidianNoteContent, String> {
    tauri::async_runtime::spawn_blocking(move || read_note_sync(&vault_path, &rel_path))
        .await
        .map_err(|_| "io-error".to_string())?
}

#[tauri::command]
pub async fn obsidian_write_note(
    vault_path: String,
    rel_path: String,
    content: String,
    expected_modified: Option<u64>,
) -> Result<ObsidianNoteContent, String> {
    tauri::async_runtime::spawn_blocking(move || {
        write_note_sync(&vault_path, &rel_path, &content, expected_modified)
    })
    .await
    .map_err(|_| "io-error".to_string())?
}

#[tauri::command]
pub async fn obsidian_create_note(
    vault_path: String,
    title: String,
    folder: Option<String>,
    content: Option<String>,
) -> Result<ObsidianNoteContent, String> {
    tauri::async_runtime::spawn_blocking(move || {
        create_note_sync(&vault_path, &title, folder.as_deref(), content.as_deref())
    })
    .await
    .map_err(|_| "io-error".to_string())?
}

#[tauri::command]
pub async fn obsidian_delete_note(vault_path: String, rel_path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || delete_note_sync(&vault_path, &rel_path))
        .await
        .map_err(|_| "io-error".to_string())?
}

#[tauri::command]
pub async fn obsidian_search(
    vault_path: String,
    query: String,
) -> Result<Vec<ObsidianSearchHit>, String> {
    tauri::async_runtime::spawn_blocking(move || search_vault_sync(&vault_path, &query))
        .await
        .map_err(|_| "io-error".to_string())?
}

#[tauri::command]
pub async fn obsidian_open_in_app(
    vault_name: String,
    rel_path: Option<String>,
) -> Result<(), String> {
    let uri = build_obsidian_uri(&vault_name, rel_path.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || crate::open_url(&uri))
        .await
        .map_err(|_| "open-failed".to_string())?
}

/// Enables WebView2 pinch gesture delivery on the notch window so canvas tools (like the Obsidian graph)
/// receive precision touchpad pinch (`wheel` with `ctrlKey: true`) and touch pinch events; the frontend
/// prevents default page zoom everywhere outside zoomable canvases.
#[cfg(windows)]
pub fn enable_pinch_events(window: &WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings5;
    use windows::core::Interface;

    let _ = window.with_webview(|webview| unsafe {
        let Ok(core) = webview.controller().CoreWebView2() else { return };
        let Ok(settings) = core.Settings() else { return };
        let _ = settings.SetIsZoomControlEnabled(true);
        if let Ok(settings5) = settings.cast::<ICoreWebView2Settings5>() {
            let _ = settings5.SetIsPinchZoomEnabled(true);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_vault(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("crest-obsidian-test-{tag}-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn path_validation_blocks_traversal_hidden_and_non_markdown() {
        assert!(validate_rel_md_path("../secret.md").is_err());
        assert!(validate_rel_md_path("Crest/../../secret.md").is_err());
        assert!(validate_rel_md_path(".obsidian/app.md").is_err());
        assert!(validate_rel_md_path("notes.txt").is_err());
        assert!(validate_rel_md_path("/etc/passwd.md").is_err());
        assert!(validate_rel_md_path("Crest/Crest.md").is_ok());
    }

    #[test]
    fn extracts_frontmatter_tags_inline_tags_and_wikilinks_ignoring_code() {
        let md = "---\ntags:\n  - projeto/crest\n  - obsidian\n---\n# Title\nSee [[Crest - Discord|Discord]] and [[Crest#Section]] and [ref](Sub/Note.md).\nInline #focus-mode and `#not-a-tag`.\n```\n[[IgnoredInFence]] #also-ignored\n```\nImage ![[diagram.png]] is skipped, note embed ![[Sub/Note]] stays.\n";
        let (tags, links, excerpt) = extract_tags_links_excerpt(md);
        assert_eq!(tags, vec!["projeto/crest", "obsidian", "focus-mode"]);
        assert_eq!(
            links,
            vec!["Crest - Discord", "Crest", "Sub/Note.md", "Sub/Note"]
        );
        assert_eq!(excerpt, "Title");
    }

    #[test]
    fn indexes_graph_edges_and_searches_vault() {
        let root = temp_vault("index");
        fs::create_dir_all(root.join("Crest")).unwrap();
        fs::create_dir_all(root.join(".obsidian")).unwrap();
        fs::write(root.join(".obsidian/ignore.md"), "hidden").unwrap();
        fs::write(
            root.join("Crest/Index.md"),
            "---\ntags: [crest]\n---\nMain hub linking [[Details|More]] and [[Missing]].\n",
        )
        .unwrap();
        fs::write(
            root.join("Crest/Details.md"),
            "Back to [[Index]] with keyword: quantum.\n",
        )
        .unwrap();

        let idx = build_index_sync(root.to_str().unwrap()).unwrap();
        assert_eq!(idx.notes.len(), 2);
        assert_eq!(idx.edges.len(), 2);
        assert!(idx
            .edges
            .iter()
            .any(|e| e.source == "Crest/Index.md" && e.target == "Crest/Details.md"));
        assert!(idx
            .edges
            .iter()
            .any(|e| e.source == "Crest/Details.md" && e.target == "Crest/Index.md"));

        let hits = search_vault_sync(root.to_str().unwrap(), "quantum").unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "Crest/Details.md");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_read_write_conflict_and_trash_delete() {
        let root = temp_vault("crud");
        let root_str = root.to_str().unwrap();

        let created = create_note_sync(root_str, "My Idea", Some("Inbox"), None).unwrap();
        assert_eq!(created.path, "Inbox/My Idea.md");
        assert!(created.content.contains("# My Idea"));
        assert_eq!(
            create_note_sync(root_str, "My Idea", Some("Inbox"), None).unwrap_err(),
            "exists"
        );

        let read = read_note_sync(root_str, &created.path).unwrap();
        assert_eq!(read.content, created.content);

        // Simulated stale expected_modified triggers conflict protection.
        let stale = read.modified.saturating_sub(10_000);
        assert_eq!(
            write_note_sync(root_str, &created.path, "overwrite", Some(stale)).unwrap_err(),
            "conflict"
        );

        let saved = write_note_sync(root_str, &created.path, "Updated text", Some(read.modified))
            .unwrap();
        assert_eq!(saved.content, "Updated text");

        delete_note_sync(root_str, &created.path).unwrap();
        assert!(!root.join("Inbox/My Idea.md").exists());
        assert!(root.join(".trash/My Idea.md").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn obsidian_uri_encodes_spaces_and_rejects_traversal() {
        let uri = build_obsidian_uri("My Brain", Some("Crest/Crest - Discord.md")).unwrap();
        assert_eq!(
            uri,
            "obsidian://open?vault=My%20Brain&file=Crest%2FCrest%20-%20Discord.md"
        );
        assert!(build_obsidian_uri("My Brain", Some("../x.md")).is_err());
    }
}
