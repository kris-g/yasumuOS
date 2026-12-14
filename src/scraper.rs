use crate::roms::DiscoveredGame;
use image::imageops::FilterType;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// How long a cached `Named_Boxarts` index file on disk stays fresh (7 days).
const INDEX_CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug, Clone)]
struct IndexedEntry {
    filename: String,
    tokens: HashSet<String>,
}

#[derive(Debug, Clone, Copy)]
struct MatchCandidate<'a> {
    filename: &'a str,
    sim: f32,
    score: f32,
    matched_tokens: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrapeReport {
    pub downloaded: usize,
    pub skipped: usize,
    pub failed: usize,
    pub details: Vec<String>,
}

fn libretro_repo_name(system_badge: &str) -> Option<&'static str> {
    match system_badge {
        "GBA" => Some("Nintendo_-_Game_Boy_Advance"),
        "GBC" => Some("Nintendo_-_Game_Boy_Color"),
        "GB" => Some("Nintendo_-_Game_Boy"),
        "SNES" => Some("Nintendo_-_Super_Nintendo_Entertainment_System"),
        "NES" => Some("Nintendo_-_Nintendo_Entertainment_System"),
        "MD" => Some("Sega_-_Mega_Drive_-_Genesis"),
        "SEGA" => Some("Sega_-_Master_System_-_Mark_III"),
        "PS1" => Some("Sony_-_PlayStation"),
        "NDS" => Some("Nintendo_-_Nintendo_DS"),
        "N64" => Some("Nintendo_-_Nintendo_64"),
        "PCE" => Some("NEC_-_PC_Engine_-_TurboGrafx_16"),
        _ => None,
    }
}

/// Percent-encodes a single URL path segment for `thumbnails.libretro.com`.
fn encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

/// Folds common Latin diacritics to ASCII lowercase for resilient accent-insensitive matching.
fn fold_accents_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let mapped = match ch {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => 'a',
            'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => 'i',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => 'u',
            'ç' | 'Ç' => 'c',
            'ñ' | 'Ñ' => 'n',
            'ý' | 'ÿ' | 'Ý' => 'y',
            other => other.to_ascii_lowercase(),
        };
        out.push(mapped);
    }
    out
}

/// Strips parenthesized `(...)` and bracketed `[...]` tags (e.g. `(France)`, `(SGB Enhanced)`, `[!]`).
fn strip_bracket_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut paren = 0usize;
    let mut brack = 0usize;
    for ch in s.chars() {
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => brack += 1,
            ']' => brack = brack.saturating_sub(1),
            _ if paren == 0 && brack == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Extracts normalized title tokens (accent-folded, noise/region words removed) for fuzzy matching.
fn normalized_tokens(raw: &str) -> Vec<String> {
    let stripped = strip_bracket_tags(raw);
    let folded = fold_accents_lower(&stripped);

    // Replace non-alphanumeric separators with spaces (keep apostrophes collapsed so "link's" -> "links")
    let mut cleaned = String::with_capacity(folded.len());
    for ch in folded.chars() {
        if ch.is_ascii_alphanumeric() {
            cleaned.push(ch);
        } else if ch == '\'' || ch == '\u{2019}' {
            // drop apostrophe so "Link's" matches "Links"
        } else {
            cleaned.push(' ');
        }
    }

    const STOP_WORDS: &[&str] = &[
        "france",
        "french",
        "usa",
        "europe",
        "world",
        "japan",
        "germany",
        "spain",
        "italy",
        "uk",
        "en",
        "fr",
        "de",
        "es",
        "it",
        "nl",
        "sv",
        "sgb",
        "cgb",
        "gb",
        "gba",
        "gbc",
        "snes",
        "nes",
        "enhanced",
        "compatible",
        "rev",
        "version",
        "edition",
        "speciale",
        "special",
        "the",
        "and",
        "of",
        "a",
        "la",
        "le",
        "les",
        "de",
        "du",
        "des",
        "v1",
        "v2",
    ];

    cleaned
        .split_whitespace()
        .filter(|w| !STOP_WORDS.contains(w))
        .map(|w| w.to_string())
        .collect()
}

/// Builds normalized query token sets for a single title string, including French->English Pokemon variants.
fn title_token_variants(title: &str) -> Vec<HashSet<String>> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut raw_variants = vec![trimmed.to_string()];

    // Add French -> English Pokemon color mappings so French ROMs also match (USA, Europe) box art.
    // Multi-word mappings must run before single-word mappings (e.g. "rouge feu" before "rouge").
    let low = fold_accents_lower(trimmed);
    if low.contains("pokemon") {
        const REPLACEMENTS: &[(&str, &str)] = &[
            ("rouge feu", "firered"),
            ("vert feuille", "leafgreen"),
            ("fire red", "firered"),
            ("leaf green", "leafgreen"),
            ("heart gold", "heartgold"),
            ("soul silver", "soulsilver"),
            ("emeraude", "emerald"),
            ("cristal", "crystal"),
            ("rouge", "red"),
            ("bleue", "blue"),
            ("bleu", "blue"),
            ("jaune", "yellow"),
            ("or", "gold"),
            ("argent", "silver"),
            ("rubis", "ruby"),
            ("saphir", "sapphire"),
            ("diamant", "diamond"),
            ("perle", "pearl"),
            ("platine", "platinum"),
        ];
        let mut translated = low.clone();
        for (fr, en) in REPLACEMENTS {
            let padded = format!(" {} ", translated.replace(['-', '_', '.', '(', ')'], " "));
            let needle = format!(" {} ", fr);
            if padded.contains(&needle) {
                translated = padded.replace(&needle, &format!(" {} ", en));
            }
        }
        if translated != low {
            raw_variants.push(translated);
        }
    }

    let mut out = Vec::new();
    for v in raw_variants {
        let set: HashSet<String> = normalized_tokens(&v).into_iter().collect();
        if !set.is_empty() && !out.contains(&set) {
            out.push(set);
        }
    }
    out
}

/// Returns whether the ROM filename or title indicates a French release.
fn rom_prefers_france(game: &DiscoveredGame) -> bool {
    let filename = Path::new(&game.rom_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let hay = format!(
        "{} {} {}",
        fold_accents_lower(filename),
        fold_accents_lower(&game.default_title),
        fold_accents_lower(&game.display_title),
    );
    hay.contains("france")
        || hay.contains("(fr)")
        || hay.contains("(fr,")
        || hay.contains(",fr)")
}

/// Region tie-breaker bonus (higher = preferred when title match score is equal).
fn region_preference(filename: &str, prefer_france: bool) -> f32 {
    let low = filename.to_ascii_lowercase();
    let mut bonus = if prefer_france && low.contains("(france)") {
        0.08
    } else if low.contains("(usa, europe)") {
        0.06
    } else if low.contains("(europe)") {
        0.05
    } else if low.contains("(usa)") {
        0.04
    } else if low.contains("(world)") {
        0.03
    } else if low.contains("(france)") {
        0.02
    } else if low.contains("(japan)") {
        -0.05
    } else {
        0.0
    };
    if low.contains("(alternate")
        || low.contains("(beta")
        || low.contains("(proto")
        || low.contains("(demo")
        || low.contains("(kiosk")
        || low.contains("(sample")
        || low.contains("(hack")
        || low.contains("[hack")
    {
        bonus -= 0.02;
    }
    bonus
}

/// Parses `.png` filenames out of a GitHub tree API JSON response.
/// Supports both the focused `master:Named_Boxarts` tree (plain filenames) and
/// legacy `master?recursive=1` responses (`Named_Boxarts/*.png`).
fn parse_github_tree_json(json_str: &str) -> Vec<String> {
    #[derive(Deserialize)]
    struct TreeEntry {
        path: String,
    }
    #[derive(Deserialize)]
    struct TreeResp {
        tree: Vec<TreeEntry>,
    }
    let Ok(parsed) = serde_json::from_str::<TreeResp>(json_str) else {
        return Vec::new();
    };
    parsed
        .tree
        .into_iter()
        .filter_map(|e| {
            let name = if e.path.contains('/') {
                e.path.strip_prefix("Named_Boxarts/")?
            } else {
                e.path.as_str()
            };
            if name.ends_with(".png") && !name.contains('/') {
                Some(name.to_string())
            } else {
                None
            }
        })
        .collect()
}

fn build_indexed_entries(filenames: Vec<String>) -> Vec<IndexedEntry> {
    filenames
        .into_iter()
        .filter_map(|filename| {
            let stem = filename.strip_suffix(".png").unwrap_or(&filename);
            let tokens: HashSet<String> = normalized_tokens(stem).into_iter().collect();
            if tokens.is_empty() {
                None
            } else {
                Some(IndexedEntry { filename, tokens })
            }
        })
        .collect()
}

fn best_match_for_queries<'a>(
    queries: &[HashSet<String>],
    entries: &'a [IndexedEntry],
    prefer_france: bool,
) -> Option<MatchCandidate<'a>> {
    if queries.is_empty() || entries.is_empty() {
        return None;
    }

    let mut best: Option<MatchCandidate<'a>> = None;

    for entry in entries {
        let mut best_sim = 0.0f32;
        let mut best_matched_tokens = 0usize;

        for q in queries {
            let inter_count = q.intersection(&entry.tokens).count();
            if inter_count == 0 {
                continue;
            }
            let inter = inter_count as f32;
            let union = q.union(&entry.tokens).count() as f32;
            let jaccard = inter / union;
            // Recall of query tokens helps when Libretro adds extra subtitle words like "Special Pikachu Edition"
            let recall = inter / (q.len() as f32);
            let precision = inter / (entry.tokens.len() as f32);
            let sim = jaccard * 0.55 + recall * 0.30 + precision * 0.15;

            // Single-token queries (e.g. "Zelda" or "Pokemon") must match nearly exactly
            // so they don't falsely grab unrelated 2-word games like "Zelda II" or "Pokemon Pinball".
            let min_sim = if q.len() == 1 { 0.85 } else { 0.65 };
            if sim >= min_sim && (sim > best_sim || (sim == best_sim && inter_count > best_matched_tokens)) {
                best_sim = sim;
                best_matched_tokens = inter_count;
            }
        }

        if best_sim > 0.0 {
            let score = best_sim + region_preference(&entry.filename, prefer_france);
            let is_better = match best {
                None => true,
                Some(prev) => score > prev.score,
            };
            if is_better {
                best = Some(MatchCandidate {
                    filename: entry.filename.as_str(),
                    sim: best_sim,
                    score,
                    matched_tokens: best_matched_tokens,
                });
            }
        }
    }

    best
}

/// Returns ordered candidate `.png` filenames for `game` in `entries`.
/// Evaluates the edited title (`custom_title`) and original title (`default_title` / ROM stem)
/// separately so editing a title to a custom nickname cleanly falls back to the original title,
/// while renaming a messy ROM filename to a real title still wins.
fn find_match_candidates_in_indexed<'a>(
    game: &DiscoveredGame,
    entries: &'a [IndexedEntry],
) -> Vec<&'a str> {
    if entries.is_empty() {
        return Vec::new();
    }

    let prefer_france = rom_prefers_france(game);

    let default_title = if !game.default_title.trim().is_empty() {
        game.default_title.trim().to_string()
    } else {
        Path::new(&game.rom_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };

    let custom_title = game
        .custom_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let disp = game.display_title.trim();
            if !disp.is_empty() && disp != default_title {
                Some(disp)
            } else {
                None
            }
        });

    let default_queries = title_token_variants(&default_title);
    let default_match = best_match_for_queries(&default_queries, entries, prefer_france);

    let Some(custom) = custom_title else {
        return default_match.into_iter().map(|m| m.filename).collect();
    };

    let custom_queries = title_token_variants(custom);
    let custom_match = best_match_for_queries(&custom_queries, entries, prefer_france);

    match (custom_match, default_match) {
        (Some(cm), Some(dm)) => {
            if cm.filename == dm.filename {
                vec![cm.filename]
            } else {
                // Prefer the original title when it is clearly a stronger or more specific match
                // (e.g. ROM "Tetris DX" shortened to "Tetris", or "Pokemon Emerald" shortened to "Pokemon").
                let default_clearly_better = dm.score > cm.score + 0.02
                    || ((dm.sim - cm.sim).abs() <= 0.02 && dm.matched_tokens > cm.matched_tokens);
                if default_clearly_better {
                    vec![dm.filename, cm.filename]
                } else {
                    vec![cm.filename, dm.filename]
                }
            }
        }
        (Some(cm), None) => vec![cm.filename],
        (None, Some(dm)) => vec![dm.filename],
        (None, None) => Vec::new(),
    }
}

/// Finds the best-matching `.png` filename from a Libretro directory index using normalized token overlap.
pub fn find_best_match_in_index<'a>(
    game: &DiscoveredGame,
    index: &'a [String],
) -> Option<&'a str> {
    let entries = build_indexed_entries(index.to_vec());
    let chosen = find_match_candidates_in_indexed(game, &entries)
        .into_iter()
        .next()?
        .to_string();
    index.iter().find(|s| s.as_str() == chosen).map(|s| s.as_str())
}

fn read_disk_index_cache(cache_dir: &Path, repo_name: &str) -> Option<Vec<String>> {
    let path = cache_dir.join(format!("{}.txt", repo_name));
    let meta = fs::metadata(&path).ok()?;
    let modified = meta.modified().ok()?;
    let age = SystemTime::now().duration_since(modified).ok()?;
    if age > INDEX_CACHE_TTL {
        return None;
    }
    let content = fs::read_to_string(&path).ok()?;
    let lines: Vec<String> = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(lines)
    }
}

fn write_disk_index_cache(cache_dir: &Path, repo_name: &str, entries: &[String]) {
    if entries.is_empty() {
        return;
    }
    if fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    let final_path = cache_dir.join(format!("{}.txt", repo_name));
    let tmp_path = cache_dir.join(format!(".{}.txt.tmp", repo_name));
    let body = entries.join("\n");
    if fs::write(&tmp_path, body).is_ok() {
        let _ = fs::rename(&tmp_path, &final_path);
    }
}

fn curl_github_json(url: &str) -> std::io::Result<std::process::Output> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--compressed",
            "--max-time",
            "20",
            "-H",
            "User-Agent: yasumuOS/0.1",
            "-H",
            "Accept: application/vnd.github+json",
            url,
        ])
        .output()?;
    // Exit code 2 indicates an unsupported option (e.g. curl built without zlib for --compressed).
    if !out.status.success() && out.status.code() == Some(2) {
        return Command::new("curl")
            .args([
                "-fsSL",
                "--max-time",
                "20",
                "-H",
                "User-Agent: yasumuOS/0.1",
                "-H",
                "Accept: application/vnd.github+json",
                url,
            ])
            .output();
    }
    Ok(out)
}

/// Fetches and caches the `Named_Boxarts/` filename listing from `libretro-thumbnails` on GitHub.
fn fetch_system_index<'a>(
    repo_name: &'static str,
    cache: &'a mut HashMap<&'static str, Vec<IndexedEntry>>,
    cache_dir: Option<&Path>,
) -> &'a [IndexedEntry] {
    if !cache.contains_key(repo_name) {
        let filenames = if let Some(cached) =
            cache_dir.and_then(|dir| read_disk_index_cache(dir, repo_name))
        {
            eprintln!(
                "[yasumu-scraper] loaded {} cached box arts for {}",
                cached.len(),
                repo_name
            );
            cached
        } else {
            let url = format!(
                "https://api.github.com/repos/libretro-thumbnails/{}/git/trees/master:Named_Boxarts",
                repo_name
            );
            let fetched = match curl_github_json(&url) {
                Ok(out) if out.status.success() => {
                    let body = String::from_utf8_lossy(&out.stdout);
                    let list = parse_github_tree_json(&body);
                    eprintln!(
                        "[yasumu-scraper] indexed {} box arts from {}",
                        list.len(),
                        repo_name
                    );
                    list
                }
                Ok(out) => {
                    eprintln!(
                        "[yasumu-scraper] index fetch failed for {} (status={}): {}",
                        repo_name,
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    );
                    Vec::new()
                }
                Err(e) => {
                    eprintln!("[yasumu-scraper] curl spawn failed for {}: {}", repo_name, e);
                    Vec::new()
                }
            };
            if let Some(dir) = cache_dir {
                write_disk_index_cache(dir, repo_name, &fetched);
            }
            fetched
        };
        cache.insert(repo_name, build_indexed_entries(filenames));
    }
    cache.get(repo_name).map(|v| v.as_slice()).unwrap_or(&[])
}

/// Libretro Thumbnails stores duplicate covers as git symlinks. Fetched raw, a
/// symlink is a short text file holding the target's name
/// (`Final Fantasy VII (Europe).png`), so read it as one.
fn symlink_target(downloaded: &[u8]) -> Option<String> {
    if downloaded.len() > 512 {
        return None;
    }
    let text = std::str::from_utf8(downloaded).ok()?.trim();
    let is_name = text.to_ascii_lowercase().ends_with(".png")
        && !text.contains(['\n', '/', '\\'])
        && !text.starts_with('.');
    is_name.then(|| text.to_string())
}

fn download_and_resize_cover(
    repo_name: &str,
    remote_filename: &str,
    tmp_path: &Path,
    dest_path: &Path,
) -> bool {
    // Follow a symlink or two (see `symlink_target`).
    let mut name = remote_filename.to_string();
    for _ in 0..3 {
        match download_cover_once(repo_name, &name, tmp_path, dest_path) {
            Download::Saved => return true,
            Download::Failed => return false,
            Download::Symlink(target) => name = target,
        }
    }
    false
}

enum Download {
    Saved,
    Failed,
    Symlink(String),
}

fn download_cover_once(
    repo_name: &str,
    remote_filename: &str,
    tmp_path: &Path,
    dest_path: &Path,
) -> Download {
    let file_enc = encode_path_segment(remote_filename);
    let url = format!(
        "https://raw.githubusercontent.com/libretro-thumbnails/{}/master/Named_Boxarts/{}",
        repo_name, file_enc
    );
    let status = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "12",
            "-H",
            "User-Agent: yasumuOS/0.1",
            "-o",
            tmp_path.to_string_lossy().as_ref(),
            &url,
        ])
        .status();

    let mut result = Download::Failed;
    if let Ok(st) = status {
        if st.success() && tmp_path.is_file() {
            if let Ok(img) = image::open(tmp_path) {
                let resized = img.resize(220, 220, FilterType::Triangle);
                if resized.save(dest_path).is_ok() {
                    result = Download::Saved;
                }
            } else if let Some(target) = fs::read(tmp_path).ok().and_then(|b| symlink_target(&b)) {
                result = Download::Symlink(target);
            }
            let _ = fs::remove_file(tmp_path);
        }
    }
    result
}

/// Attempts to download and resize box art for a single game into `<rom_dir>/Imgs/<stem>.png`.
pub fn scrape_cover_for_game(game: &DiscoveredGame) -> Result<PathBuf, String> {
    scrape_cover_for_game_with_cache(game, None)
}

/// Attempts to download and resize box art for a single game, reusing a disk index cache when provided.
pub fn scrape_cover_for_game_with_cache(
    game: &DiscoveredGame,
    cache_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let mut cache = HashMap::new();
    scrape_cover_with_cache(game, &mut cache, cache_dir)
}

fn scrape_cover_with_cache(
    game: &DiscoveredGame,
    index_cache: &mut HashMap<&'static str, Vec<IndexedEntry>>,
    cache_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let repo_name = libretro_repo_name(&game.system_badge)
        .ok_or_else(|| format!("unsupported system {}", game.system_badge))?;

    let rom_path = Path::new(&game.rom_path);
    let rom_dir = rom_path
        .parent()
        .ok_or_else(|| "invalid rom parent dir".to_string())?;
    let stem = rom_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "invalid rom filename".to_string())?;

    let imgs_dir = rom_dir.join("Imgs");
    fs::create_dir_all(&imgs_dir).map_err(|e| format!("create Imgs dir: {}", e))?;
    let dest_path = imgs_dir.join(format!("{}.png", stem));
    let tmp_path = imgs_dir.join(format!(".{}.tmp.png", stem));

    // Also try alternate repos for GB/GBC/GBA overlap (e.g. .7z in root ROMS defaults to GBC,
    // while Pokemon Red/Blue/Yellow/Super Mario Land 2 are in GB and Pokemon Emerald is in GBA)
    let mut repos = vec![repo_name];
    if game.system_badge == "GBC" {
        repos.push("Nintendo_-_Game_Boy");
        repos.push("Nintendo_-_Game_Boy_Advance");
    } else if game.system_badge == "GB" {
        repos.push("Nintendo_-_Game_Boy_Color");
    }

    for repo in repos {
        let candidates: Vec<String> = {
            let idx = fetch_system_index(repo, index_cache, cache_dir);
            find_match_candidates_in_indexed(game, idx)
                .into_iter()
                .map(|s| s.to_string())
                .collect()
        };
        for remote_png in candidates {
            eprintln!(
                "[yasumu-scraper] matched '{}' (orig='{}') -> {}/{}",
                game.display_title, game.default_title, repo, remote_png
            );
            if download_and_resize_cover(repo, &remote_png, &tmp_path, &dest_path) {
                return Ok(dest_path);
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    Err(format!("no cover found for {}", game.display_title))
}

/// Scrapes missing covers for all provided games (skips games that already have `box_art_path`).
/// Fetches each Libretro system's `Named_Boxarts/` index once and matches titles fuzzily.
pub fn scrape_missing_covers(games: &[DiscoveredGame]) -> ScrapeReport {
    scrape_missing_covers_with_cache(games, None)
}

/// Scrapes missing covers for all provided games, reusing a disk index cache in `cache_dir`.
pub fn scrape_missing_covers_with_cache(
    games: &[DiscoveredGame],
    cache_dir: Option<&Path>,
) -> ScrapeReport {
    let mut downloaded = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut details = Vec::new();
    let mut index_cache: HashMap<&'static str, Vec<IndexedEntry>> = HashMap::new();

    for game in games {
        if game.box_art_path.is_some() {
            skipped += 1;
            continue;
        }
        match scrape_cover_with_cache(game, &mut index_cache, cache_dir) {
            Ok(_) => {
                downloaded += 1;
                details.push(format!("OK: {}", game.display_title));
            }
            Err(e) => {
                failed += 1;
                details.push(format!("MISS: {}", e));
            }
        }
    }

    ScrapeReport {
        downloaded,
        skipped,
        failed,
        details,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_game(title: &str, badge: &str) -> DiscoveredGame {
        DiscoveredGame {
            id: title.to_string(),
            default_title: title.to_string(),
            display_title: title.to_string(),
            custom_title: None,
            rom_path: format!("/roms/{}/{}.zip", badge, title),
            system_badge: badge.to_string(),
            core_so: "gambatte_libretro.so".to_string(),
            core_override: None,
            allowed: true,
            box_art_path: None,
        }
    }

    #[test]
    fn follows_libretro_symlinks() {
        assert_eq!(
            symlink_target(b"Final Fantasy VII (Europe).png"),
            Some("Final Fantasy VII (Europe).png".to_string())
        );
        assert_eq!(
            symlink_target(b"Tetris (World).png\n"),
            Some("Tetris (World).png".to_string())
        );
        assert_eq!(symlink_target(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(symlink_target(b"../../etc/passwd.png"), None);
        assert_eq!(symlink_target(b"404: Not Found"), None);
    }

    #[test]
    fn test_fuzzy_matcher_real_french_and_messy_roms() {
        let index = vec![
            "Legend of Zelda, The - Link's Awakening DX (France) (SGB Enhanced) (GB Compatible).png".to_string(),
            "Legend of Zelda, The - Link's Awakening DX (USA, Europe) (Rev 2) (SGB Enhanced) (GB Compatible).png".to_string(),
            "Pokemon - Version Jaune - Edition Speciale Pikachu (France) (CGB+SGB Enhanced).png".to_string(),
            "Pokemon - Yellow Version - Special Pikachu Edition (USA, Europe) (CGB+SGB Enhanced).png".to_string(),
            "Pokemon - Emerald Version (USA, Europe).png".to_string(),
            "Pokemon - Crystal Version (USA, Europe) (Rev 1).png".to_string(),
            "Super Mario All-Stars + Super Mario World (USA).png".to_string(),
            "Super Mario World (USA).png".to_string(),
        ];

        assert_eq!(
            find_best_match_in_index(&fake_game("Legend of Zelda The - Link's Awakening DX France", "GBC"), &index),
            Some("Legend of Zelda, The - Link's Awakening DX (France) (SGB Enhanced) (GB Compatible).png")
        );
        assert_eq!(
            find_best_match_in_index(&fake_game("Pokemon - Version Jaune - Edition Speciale Pikachu France SGB Enhanced", "GBC"), &index),
            Some("Pokemon - Version Jaune - Edition Speciale Pikachu (France) (CGB+SGB Enhanced).png")
        );
        // French ROM matching English (USA, Europe) when no French box art is in index
        assert_eq!(
            find_best_match_in_index(&fake_game("Pokemon - Version Emeraude France", "GBA"), &index),
            Some("Pokemon - Emerald Version (USA, Europe).png")
        );
        assert_eq!(
            find_best_match_in_index(&fake_game("Pokemon - Version Cristal France", "GBC"), &index),
            Some("Pokemon - Crystal Version (USA, Europe) (Rev 1).png")
        );
        assert_eq!(
            find_best_match_in_index(&fake_game("Super Mario All-Stars and Super Mario World", "SNES"), &index),
            Some("Super Mario All-Stars + Super Mario World (USA).png")
        );
        // Unrelated game must not false-match
        assert_eq!(
            find_best_match_in_index(&fake_game("Metroid Fusion", "GBA"), &index),
            None
        );
    }

    #[test]
    fn test_parse_github_tree_json() {
        // Legacy recursive tree response
        let json = r#"{
            "tree": [
                {"path": "README.md"},
                {"path": "Named_Boxarts/Super Mario World (USA).png"},
                {"path": "Named_Boxarts/Pokemon - Emerald Version (USA, Europe).png"},
                {"path": "Named_Snaps/Super Mario World (USA).png"}
            ]
        }"#;
        let parsed = parse_github_tree_json(json);
        assert_eq!(
            parsed,
            vec![
                "Super Mario World (USA).png",
                "Pokemon - Emerald Version (USA, Europe).png"
            ]
        );

        // Focused master:Named_Boxarts tree response (direct filenames)
        let direct_json = r#"{
            "tree": [
                {"path": "Super Mario World (USA).png"},
                {"path": "Pokemon - FireRed Version (USA, Europe).png"},
                {"path": "subdir/ignored.png"},
                {"path": "README.md"}
            ]
        }"#;
        let parsed_direct = parse_github_tree_json(direct_json);
        assert_eq!(
            parsed_direct,
            vec![
                "Super Mario World (USA).png",
                "Pokemon - FireRed Version (USA, Europe).png"
            ]
        );
    }

    #[test]
    fn test_edited_title_falls_back_to_original_title() {
        let index = vec![
            "Pokemon (USA).png".to_string(),
            "Pokemon - Emerald Version (USA, Europe).png".to_string(),
            "Pokemon - FireRed Version (USA, Europe).png".to_string(),
            "Pokemon - LeafGreen Version (USA, Europe).png".to_string(),
            "Pokemon - Pinball (USA).png".to_string(),
            "Legend of Zelda, The - Link's Awakening DX (France) (SGB Enhanced).png".to_string(),
            "Legend of Zelda, The - Link's Awakening DX (USA, Europe).png".to_string(),
            "Zelda II (USA).png".to_string(),
            "Tetris (World).png".to_string(),
            "Tetris DX (World).png".to_string(),
            "Super Mario Land (World).png".to_string(),
            "Super Mario Land 2 - 6 Golden Coins (USA, Europe).png".to_string(),
            "Super Mario World (USA).png".to_string(),
        ];

        // 1. Custom nickname with no match falls back to original title
        let mut g1 = fake_game("Pokemon - Emerald Version", "GBA");
        g1.custom_title = Some("Le jeu d'Arthur".to_string());
        g1.display_title = "Le jeu d'Arthur".to_string();
        assert_eq!(
            find_best_match_in_index(&g1, &index),
            Some("Pokemon - Emerald Version (USA, Europe).png")
        );

        // 2. Shortened custom title "Zelda" doesn't falsely match "Zelda II", falls back to Link's Awakening DX (France) via rom_path
        let mut g2 = fake_game("Legend of Zelda, The - Link's Awakening DX", "GBC");
        g2.rom_path = "/roms/GBC/Legend of Zelda, The - Link's Awakening DX (France).gbc".to_string();
        g2.custom_title = Some("Zelda".to_string());
        g2.display_title = "Zelda".to_string();
        assert_eq!(
            find_best_match_in_index(&g2, &index),
            Some("Legend of Zelda, The - Link's Awakening DX (France) (SGB Enhanced).png")
        );

        // 3. Shortened custom title "Pokemon" doesn't hijack "Pokemon - Emerald Version" with generic "Pokemon (USA).png"
        let mut g3 = fake_game("Pokemon - Emerald Version", "GBA");
        g3.custom_title = Some("Pokemon".to_string());
        g3.display_title = "Pokemon".to_string();
        assert_eq!(
            find_best_match_in_index(&g3, &index),
            Some("Pokemon - Emerald Version (USA, Europe).png")
        );

        // 4. Shortened custom title "Tetris" doesn't hijack "Tetris DX" with "Tetris (World).png"
        let mut g4 = fake_game("Tetris DX", "GBC");
        g4.custom_title = Some("Tetris".to_string());
        g4.display_title = "Tetris".to_string();
        assert_eq!(
            find_best_match_in_index(&g4, &index),
            Some("Tetris DX (World).png")
        );

        // 5. Shortened custom title "Super Mario Land" doesn't hijack "Super Mario Land 2 - 6 Golden Coins"
        let mut g5 = fake_game("Super Mario Land 2 - 6 Golden Coins", "GB");
        g5.custom_title = Some("Super Mario Land".to_string());
        g5.display_title = "Super Mario Land".to_string();
        assert_eq!(
            find_best_match_in_index(&g5, &index),
            Some("Super Mario Land 2 - 6 Golden Coins (USA, Europe).png")
        );

        // 6. Cryptic ROM filename fixed via custom title uses custom title
        let mut g6 = fake_game("smw_v2", "SNES");
        g6.custom_title = Some("Super Mario World".to_string());
        g6.display_title = "Super Mario World".to_string();
        assert_eq!(
            find_best_match_in_index(&g6, &index),
            Some("Super Mario World (USA).png")
        );

        // 7. French multi-word Pokemon versions ("Rouge Feu", "Vert Feuille") map properly to FireRed / LeafGreen
        assert_eq!(
            find_best_match_in_index(&fake_game("Pokemon - Version Rouge Feu", "GBA"), &index),
            Some("Pokemon - FireRed Version (USA, Europe).png")
        );
        assert_eq!(
            find_best_match_in_index(&fake_game("Pokemon - Version Vert Feuille", "GBA"), &index),
            Some("Pokemon - LeafGreen Version (USA, Europe).png")
        );
    }

    #[test]
    fn test_disk_index_cache_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let entries = vec![
            "Super Mario World (USA).png".to_string(),
            "Tetris (World).png".to_string(),
        ];
        assert_eq!(read_disk_index_cache(tmp.path(), "Test_Repo"), None);
        write_disk_index_cache(tmp.path(), "Test_Repo", &entries);
        assert_eq!(
            read_disk_index_cache(tmp.path(), "Test_Repo"),
            Some(entries)
        );
    }
}
