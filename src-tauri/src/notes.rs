//! The notes folder: listing, reading, writing, creating, renaming, deleting
//! and searching plain text notes. Every path the UI sends is relative to the
//! notes folder (with `/` separators) and is checked to stay inside it.

use crate::settings::tr;
use serde::Serialize;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Names never listed or synced: hidden files, our temp files, OS litter.
pub fn ignored(name: &str) -> bool {
    name.starts_with('.')
        || name.starts_with('~')
        || name.ends_with(".tmp")
        || name.ends_with(".notestar-tmp")
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
        || name == "Icon\r"
}

/// The hidden files synced with the notes: the stars and the colours.
pub const META_FILES: &[&str] = &[crate::stars::FILE, crate::colors::FILE];

/// Is `rel` one of the synced hidden files?
pub fn is_meta(rel: &str) -> bool {
    crate::stars::is_file(rel) || crate::colors::is_file(rel)
}

/// A path the remote listings skip (the stars and colours files are hidden but synced).
pub fn ignored_rel(rel: &str) -> bool {
    !is_meta(rel) && rel.split('/').any(ignored)
}

/// Is `name` a note (by extension)? `exts` empty = every file.
pub fn is_note(name: &str, exts: &[String]) -> bool {
    if ignored(name) {
        return false;
    }
    if exts.is_empty() {
        return true;
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => exts.iter().any(|e| e.eq_ignore_ascii_case(ext)),
        _ => false,
    }
}

/// `root` + relative path, refusing `..`, absolute paths and drive prefixes.
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.replace('\\', "/");
    let rel = rel.trim_matches('/');
    let mut out = root.to_path_buf();
    for part in Path::new(rel).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return Err(format!("{}: {rel}", tr("Érvénytelen útvonal", "Invalid path"))),
        }
    }
    Ok(out)
}

pub fn mtime_ms(m: &std::fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[derive(Serialize, Clone, Debug)]
pub struct Entry {
    /// Relative path with `/` separators
    pub rel: String,
    pub dir: bool,
    pub size: u64,
    /// Modification time, ms since 1970
    pub mtime: i64,
    /// A picture (attachment), not a note
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub image: bool,
}

/// Every folder and note under `root` (hidden ones skipped).
pub fn list(root: &Path, exts: &[String]) -> Result<Vec<Entry>, String> {
    if !root.is_dir() {
        std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    }
    let mut out = vec![];
    walk(root, "", exts, &mut out, 0);
    Ok(out)
}

fn walk(dir: &Path, prefix: &str, exts: &[String], out: &mut Vec<Entry>, depth: u32) {
    if depth > 32 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if ignored(&name) {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        let Ok(m) = e.metadata() else { continue };
        if ft.is_dir() {
            out.push(Entry { rel: rel.clone(), dir: true, size: 0, mtime: mtime_ms(&m), image: false });
            walk(&e.path(), &rel, exts, out, depth + 1);
        } else if is_note(&name, exts) {
            out.push(Entry { rel, dir: false, size: m.len(), mtime: mtime_ms(&m), image: image_mime(&name).is_some() });
        }
    }
}

#[derive(Serialize)]
pub struct Note {
    pub text: String,
    pub mtime: i64,
    pub size: u64,
    /// The file is not valid UTF-8 (shown read-only so it is not damaged)
    pub lossy: bool,
}

/// Bytes → text: UTF-8 (a BOM is dropped), else a lossy copy.
pub fn decode(buf: &[u8]) -> (String, bool) {
    let b = buf.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(buf);
    match std::str::from_utf8(b) {
        Ok(s) => (s.to_string(), false),
        Err(_) => (String::from_utf8_lossy(b).into_owned(), true),
    }
}

pub fn read(root: &Path, rel: &str) -> Result<Note, String> {
    let p = safe_join(root, rel)?;
    let buf = std::fs::read(&p).map_err(|e| format!("{rel}: {e}"))?;
    let m = std::fs::metadata(&p).map_err(|e| e.to_string())?;
    let (text, lossy) = decode(&buf);
    Ok(Note { text, mtime: mtime_ms(&m), size: m.len(), lossy })
}

/// Writes through a temp file + rename, so a crash never leaves half a note.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.notestar-tmp"));
    std::fs::write(&tmp, data).map_err(|e| format!("{}: {e}", path.display()))?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

#[derive(Serialize)]
pub struct Saved {
    pub mtime: i64,
    pub size: u64,
}

/// Saves a note. `expect` (the mtime the editor loaded) guards against
/// overwriting a newer version written by a sync or another program.
pub fn write(root: &Path, rel: &str, text: &str, expect: Option<i64>, force: bool) -> Result<Saved, String> {
    let p = safe_join(root, rel)?;
    if let (Some(exp), false) = (expect, force) {
        if let Ok(m) = std::fs::metadata(&p) {
            if exp > 0 && mtime_ms(&m) != exp {
                return Err("NOTE_CHANGED".into());
            }
        }
    }
    write_atomic(&p, text.as_bytes())?;
    let m = std::fs::metadata(&p).map_err(|e| e.to_string())?;
    Ok(Saved { mtime: mtime_ms(&m), size: m.len() })
}

/// Characters not allowed in file names on Windows / macOS / Linux.
pub fn clean_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '-' } else { c })
        .collect();
    s.trim().trim_end_matches('.').trim().chars().take(120).collect()
}

/// A path in `dir` named `stem.ext`, `stem 2.ext`, ... that does not exist yet.
pub fn unique(root: &Path, dir: &str, stem: &str, ext: &str) -> Result<String, String> {
    let dir = dir.trim_matches('/');
    for n in 1..10_000 {
        let name = if n == 1 { format!("{stem}{ext}") } else { format!("{stem} {n}{ext}") };
        let rel = if dir.is_empty() { name } else { format!("{dir}/{name}") };
        if !safe_join(root, &rel)?.exists() {
            return Ok(rel);
        }
    }
    Err(tr("Nem található szabad fájlnév.", "No free file name found."))
}

// ───────────────────────── images ─────────────────────────

/// Image files a note can show; they are synced along with the notes.
pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "avif", "ico"];
/// Images are pasted / dropped into this folder next to the note.
pub const ATTACH_DIR: &str = "attachments";
const MAX_IMAGE: u64 = 50 * 1024 * 1024;

fn image_mime(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        _ => return None,
    })
}

/// Stores an image for the note `note_rel` in `<its folder>/attachments/` under a
/// free name; returns the new file's path relative to the notes folder.
pub fn save_image(root: &Path, note_rel: &str, name: &str, data: &[u8]) -> Result<String, String> {
    if data.len() as u64 > MAX_IMAGE {
        return Err(tr("A kép túl nagy (legfeljebb 50 MB).", "The image is too large (50 MB at most)."));
    }
    let name = clean_name(name.rsplit(['/', '\\']).next().unwrap_or(name));
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && image_mime(&name).is_some() => (s.to_string(), format!(".{}", e.to_ascii_lowercase())),
        _ => return Err(tr("Ez nem támogatott képformátum.", "This is not a supported image format.")),
    };
    let note_dir = note_rel.replace('\\', "/").rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
    let dir = if note_dir.is_empty() { ATTACH_DIR.to_string() } else { format!("{note_dir}/{ATTACH_DIR}") };
    std::fs::create_dir_all(safe_join(root, &dir)?).map_err(|e| e.to_string())?;
    let rel = unique(root, &dir, &stem, &ext)?;
    write_atomic(&safe_join(root, &rel)?, data)?;
    Ok(rel)
}

/// Copies an image file from anywhere (picked in a dialog) next to the note.
pub fn import_image(root: &Path, note_rel: &str, path: &Path) -> Result<String, String> {
    let m = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if m.len() > MAX_IMAGE {
        return Err(tr("A kép túl nagy (legfeljebb 50 MB).", "The image is too large (50 MB at most)."));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    save_image(root, note_rel, &name, &data)
}

/// An image inside the notes folder as a `data:` URL for the preview.
pub fn image_data_url(root: &Path, rel: &str) -> Result<String, String> {
    use base64::Engine;
    let mime = image_mime(rel).ok_or_else(|| tr("Ez nem támogatott képformátum.", "This is not a supported image format."))?;
    let p = safe_join(root, rel)?;
    let m = std::fs::metadata(&p).map_err(|e| e.to_string())?;
    if m.len() > MAX_IMAGE {
        return Err(tr("A kép túl nagy (legfeljebb 50 MB).", "The image is too large (50 MB at most)."));
    }
    let data = std::fs::read(&p).map_err(|e| e.to_string())?;
    Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(data)))
}

/// Creates an empty note (or one starting with `# title`) and returns its path.
pub fn create(root: &Path, dir: &str, title: &str, ext: &str) -> Result<String, String> {
    let stem = clean_name(title);
    let stem = if stem.is_empty() { tr("Új jegyzet", "New note") } else { stem };
    let ext = format!(".{}", ext.trim_start_matches('.'));
    let rel = unique(root, dir, &stem, &ext)?;
    let body = if ext == ".md" && !title.trim().is_empty() { format!("# {}\n\n", title.trim()) } else { String::new() };
    write_atomic(&safe_join(root, &rel)?, body.as_bytes())?;
    Ok(rel)
}

pub fn create_dir(root: &Path, parent: &str, name: &str) -> Result<String, String> {
    let name = clean_name(name);
    if name.is_empty() {
        return Err(tr("Adj meg egy nevet.", "Enter a name."));
    }
    let parent = parent.trim_matches('/');
    let rel = if parent.is_empty() { name } else { format!("{parent}/{name}") };
    let p = safe_join(root, &rel)?;
    if p.exists() {
        return Err(format!("{}: {rel}", tr("Már létezik", "Already exists")));
    }
    std::fs::create_dir_all(&p).map_err(|e| format!("{rel}: {e}"))?;
    Ok(rel)
}

/// Renames or moves a note / folder (inside the notes folder).
pub fn rename(root: &Path, from: &str, to: &str) -> Result<(), String> {
    let a = safe_join(root, from)?;
    let b = safe_join(root, to)?;
    if a == b {
        return Ok(());
    }
    if b.starts_with(&a) {
        return Err(tr("Egy mappát nem lehet önmagába mozgatni.", "A folder cannot be moved into itself."));
    }
    // only the letter case changes: allowed on case-insensitive file systems
    let same_file = from.to_lowercase() == to.to_lowercase();
    if b.exists() && !same_file {
        return Err(format!("{}: {to}", tr("Már létezik", "Already exists")));
    }
    if let Some(parent) = b.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&a, &b).map_err(|e| format!("{from} → {to}: {e}"))
}

/// Moves a note or folder to the recycle bin.
pub fn delete(root: &Path, rel: &str) -> Result<(), String> {
    let p = safe_join(root, rel)?;
    if p == root {
        return Err(tr("A jegyzetmappa nem törölhető.", "The notes folder cannot be deleted."));
    }
    to_trash(&p).map_err(|e| format!("{rel}: {e}"))
}

#[cfg(desktop)]
pub fn to_trash(p: &Path) -> Result<(), String> {
    trash::delete(p).map_err(|e| e.to_string())
}

/// Phones have no system recycle bin for files: deleted notes go to a "NoteStar Trash"
/// folder next to the notes folder and are really removed after 30 days.
#[cfg(any(mobile, test))]
fn move_to_trash_dir(p: &Path, trash: &Path) -> Result<(), String> {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);
    std::fs::create_dir_all(trash).map_err(|e| e.to_string())?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    // the name starts with the time of the deletion (the mtime is that of the last edit)
    for e in std::fs::read_dir(trash).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(ms) = name.split('-').next().and_then(|t| t.parse::<u64>().ok()) else { continue };
        if now.saturating_sub(Duration::from_millis(ms)) > KEEP {
            let path = e.path();
            let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        }
    }
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut ms = now.as_millis() as u64;
    let mut to = trash.join(format!("{ms}-{name}"));
    while to.exists() {
        ms += 1;
        to = trash.join(format!("{ms}-{name}"));
    }
    std::fs::rename(p, &to).map_err(|e| e.to_string())
}

#[cfg(mobile)]
static TRASH_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(mobile)]
pub fn set_trash_dir(dir: PathBuf) {
    let _ = TRASH_DIR.set(dir);
}

#[cfg(mobile)]
pub fn to_trash(p: &Path) -> Result<(), String> {
    move_to_trash_dir(p, TRASH_DIR.get().ok_or("no trash folder")?)
}

#[derive(Serialize)]
pub struct Match {
    /// 1-based line number
    pub line: usize,
    pub snippet: String,
}

#[derive(Serialize)]
pub struct Hit {
    pub rel: String,
    /// 1-based line of the first match (0 = only the name matched)
    pub line: usize,
    pub snippet: String,
    pub count: usize,
    /// the first matching lines (at most MAX_LINES_PER_NOTE)
    pub matches: Vec<Match>,
    pub name_hit: bool,
}

const MAX_LINES_PER_NOTE: usize = 30;

/// How to match: case-sensitive and/or whole words only.
#[derive(Clone, Copy, Default)]
pub struct SearchOpts {
    pub case: bool,
    pub word: bool,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Char indexes of every match of `q` in `line` (`q` already lower-cased when not case-sensitive).
fn find_all(line: &str, q: &str, o: SearchOpts) -> Vec<usize> {
    let hay: Vec<char> = if o.case { line.chars().collect() } else { line.to_lowercase().chars().collect() };
    let needle: Vec<char> = q.chars().collect();
    let mut out = vec![];
    if needle.is_empty() || needle.len() > hay.len() {
        return out;
    }
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()] == needle[..] {
            let ok = !o.word
                || ((i == 0 || !is_word_char(hay[i - 1])) && (i + needle.len() == hay.len() || !is_word_char(hay[i + needle.len()])));
            if ok {
                out.push(i);
                i += needle.len();
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Full-text search in every note; name matches count too.
pub fn search(root: &Path, exts: &[String], query: &str, o: SearchOpts, max: usize) -> Result<Vec<Hit>, String> {
    let q = if o.case { query.trim().to_string() } else { query.trim().to_lowercase() };
    if q.is_empty() {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for e in list(root, exts)? {
        if e.dir || e.image || e.size > 8 * 1024 * 1024 {
            continue;
        }
        let Ok(buf) = std::fs::read(root.join(&e.rel)) else { continue };
        let (text, _) = decode(&buf);
        let mut matches = vec![];
        let mut count = 0;
        for (i, line) in text.lines().enumerate() {
            let at = find_all(line, &q, o);
            if !at.is_empty() {
                count += at.len();
                if matches.len() < MAX_LINES_PER_NOTE {
                    matches.push(Match { line: i + 1, snippet: snippet(line, at[0]) });
                }
            }
        }
        let name = e.rel.rsplit('/').next().unwrap_or(&e.rel);
        let name_hit = !find_all(name, &q, o).is_empty();
        if count > 0 || name_hit {
            let (line, snip) = matches.first().map(|m| (m.line, m.snippet.clone())).unwrap_or((0, String::new()));
            out.push(Hit { rel: e.rel, line, snippet: snip, count, matches, name_hit });
        }
    }
    // name matches first, then the most matches
    out.sort_by(|a, b| b.name_hit.cmp(&a.name_hit).then(b.count.cmp(&a.count)).then(a.rel.cmp(&b.rel)));
    out.truncate(max);
    Ok(out)
}

/// About 120 characters of `line` around the match at char index `at`.
fn snippet(line: &str, at: usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    let at = at.min(chars.len());
    let start = at.saturating_sub(40);
    let end = (at + 80).min(chars.len());
    let mut s: String = chars[start..end].iter().collect();
    if start > 0 {
        s = format!("…{}", s.trim_start());
    }
    if end < chars.len() {
        s.push('…');
    }
    s.trim().to_string()
}

// ───────────────────────── import ─────────────────────────

const MAX_IMPORT: usize = 16 * 1024 * 1024;

/// A note file dropped from outside: stored in `dir` under a free name. Returns its path.
/// The bytes are kept as they are (a non-UTF-8 file opens read-only, like any other).
pub fn import_note(root: &Path, dir: &str, name: &str, data: &[u8], exts: &[String]) -> Result<String, String> {
    if data.len() > MAX_IMPORT {
        return Err(tr("A fájl túl nagy (legfeljebb 16 MB).", "The file is too large (16 MB at most)."));
    }
    let name = clean_name(name.rsplit(['/', '\\']).next().unwrap_or(name));
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), e.to_lowercase()),
        _ => (name.clone(), "md".to_string()),
    };
    if stem.is_empty() || !is_note(&format!("{stem}.{ext}"), exts) {
        return Err(tr("Ez a fájltípus nem jegyzet (lásd Beállítások → Kiterjesztések).", "This file type is not a note (see Settings → Extensions)."));
    }
    let dir = dir.trim_matches('/');
    if !dir.is_empty() {
        std::fs::create_dir_all(safe_join(root, dir)?).map_err(|e| e.to_string())?;
    }
    let rel = unique(root, dir, &stem, &format!(".{ext}"))?;
    write_atomic(&safe_join(root, &rel)?, data)?;
    Ok(rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_trash_keeps_and_expires() {
        let base = std::env::temp_dir().join(format!("notestar-trash-{}", std::process::id()));
        let trash = base.join("trash");
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::write(trash.join("1000-old.md"), "old").unwrap();
        for text in ["one", "two"] {
            std::fs::write(base.join("a.md"), text).unwrap();
            move_to_trash_dir(&base.join("a.md"), &trash).unwrap();
        }
        assert!(!base.join("a.md").exists());
        assert!(!trash.join("1000-old.md").exists());
        assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 2);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn images_go_next_to_the_note() {
        let root = std::env::temp_dir().join(format!("notestar-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Work")).unwrap();
        let a = save_image(&root, "Work/plan.md", "shot.PNG", b"\x89PNG").unwrap();
        assert_eq!(a, "Work/attachments/shot.png");
        let b = save_image(&root, "Work/plan.md", "C:\\x\\shot.png", b"\x89PNG").unwrap();
        assert_eq!(b, "Work/attachments/shot 2.png");
        assert_eq!(save_image(&root, "top.md", "a.gif", b"GIF").unwrap(), "attachments/a.gif");
        assert!(save_image(&root, "top.md", "evil.exe", b"MZ").is_err());
        assert!(image_data_url(&root, &a).unwrap().starts_with("data:image/png;base64,"));
        assert!(image_data_url(&root, "../x.png").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn safe_join_refuses_escapes() {
        let root = Path::new("/notes");
        assert!(safe_join(root, "a/b.md").is_ok());
        assert!(safe_join(root, "../x.md").is_err());
        assert!(safe_join(root, "a/../../x.md").is_err());
        assert_eq!(safe_join(root, "/a/b.md").unwrap(), Path::new("/notes/a/b.md"));
    }

    #[test]
    fn note_filter() {
        let exts = vec!["md".to_string(), "txt".to_string()];
        assert!(is_note("a.md", &exts));
        assert!(is_note("A.TXT", &exts));
        assert!(!is_note("a.png", &exts));
        assert!(!is_note(".md", &exts));
        assert!(!is_note(".hidden.md", &exts));
        assert!(is_note("x.png", &[]));
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("a/b:c?"), "a-b-c-");
        assert_eq!(clean_name("  hello.  "), "hello");
    }

    #[test]
    fn snippet_handles_unicode() {
        let line = "Árvíztűrő tükörfúrógép és még sok más szöveg";
        let at = find_all(line, "tükör", SearchOpts::default());
        assert_eq!(at, vec![10]);
        assert!(snippet(line, at[0]).contains("tükörfúrógép"));
    }

    #[test]
    fn search_options() {
        let o = SearchOpts::default();
        assert_eq!(find_all("Alma alma almafa", "alma", o).len(), 3);
        assert_eq!(find_all("Alma alma almafa", "alma", SearchOpts { case: true, word: false }).len(), 2);
        assert_eq!(find_all("Alma alma almafa", "alma", SearchOpts { case: false, word: true }).len(), 2);
        assert_eq!(find_all("aaaa", "aa", o).len(), 2);
    }

    #[test]
    fn import_keeps_name_and_ext() {
        let root = std::env::temp_dir().join(format!("notestar-imp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let exts = vec!["md".to_string(), "txt".to_string()];
        assert_eq!(import_note(&root, "", "C:\\x\\Readme.md", b"# hi", &exts).unwrap(), "Readme.md");
        assert_eq!(import_note(&root, "", "Readme.md", b"# hi", &exts).unwrap(), "Readme 2.md");
        assert_eq!(import_note(&root, "Sub", "a.TXT", b"x", &exts).unwrap(), "Sub/a.txt");
        assert!(import_note(&root, "", "x.exe", b"x", &exts).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
