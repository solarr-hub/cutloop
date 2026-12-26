//! Caption looks: ready-made ones, your own, and previews.
//!
//! A look is nothing more than caption settings with a name. Previews are drawn by the same code
//! and the same FFmpeg filter that burn captions into clips, so what you pick is what you get.

use crate::captions::{self, CaptionStyle, LOOK_KEYS, Word};
use crate::{config, db, jobs, vault};
use axum::extract::{Multipart, Path as AxPath, Query};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use tokio::sync::Semaphore;

/// id, name, settings. `fonts` lists what to try, best first; the first one on this computer wins.
fn built_in() -> Vec<(&'static str, &'static str, Value)> {
    let heavy = ["Arial Black", "Archivo Black", "Helvetica Neue", "DejaVu Sans"];
    let tall = ["Impact", "Anton", "Haettenschweiler", "DejaVu Sans Condensed"];
    let sign = ["Bahnschrift", "DIN Condensed", "Roboto Condensed", "DejaVu Sans Condensed"];
    vec![
        ("loud", "Loud", json!({"fonts": heavy, "font_size": 92, "color": "#FFFFFF", "highlight_color": "#FFE600", "outline": 6, "shadow": 2})),
        ("marker", "Marker", json!({"fonts": heavy, "font_size": 86, "outline": 5, "shadow": 0, "highlight_color": "#FFFFFF", "boxed": "word", "box_color": "#7A3CFF", "active_scale": 100})),
        ("one-word", "One word", json!({"fonts": tall, "font_size": 170, "words_per_chunk": 1, "style": "white", "motion": "slam", "outline": 8, "shadow": 3, "keywords": true, "highlight_color": "#FF3B30"})),
        ("neon", "Neon", json!({"fonts": sign, "font_size": 96, "outline": 2, "shadow": 0, "outline_color": "#00E0FF", "glow": 18, "glow_color": "#00BFFF", "highlight_color": "#9DF6FF", "motion": "rise"})),
        ("meme", "Meme", json!({"fonts": tall, "font_size": 112, "style": "white", "words_per_chunk": 4, "outline": 8, "shadow": 0})),
        ("tape", "Tape", json!({"fonts": sign, "font_size": 84, "style": "build", "words_per_chunk": 4, "color": "#2A1019", "highlight_color": "#C22A0C", "outline": 0, "shadow": 0, "boxed": "line", "box_color": "#F6E3CF", "tilt": 2, "uppercase": false})),
        ("sing-along", "Sing-along", json!({"fonts": heavy, "font_size": 84, "style": "karaoke", "words_per_chunk": 4, "highlight_color": "#6FDCC0", "outline": 6, "shadow": 0})),
        ("comic", "Comic", json!({"fonts": ["Comic Sans MS", "Bangers", "Chalkboard SE", "DejaVu Sans"], "font_size": 98, "words_per_chunk": 2, "color": "#FFE94A", "highlight_color": "#FFFFFF", "outline": 9, "shadow": 6, "motion": "bounce", "tilt": 4})),
        ("glitch", "Glitch", json!({"fonts": sign, "font_size": 100, "style": "white", "words_per_chunk": 2, "outline": 3, "shadow": 0, "split": 9, "motion": "shake"})),
        ("terminal", "Terminal", json!({"fonts": ["Consolas", "Menlo", "DejaVu Sans Mono", "Courier New"], "font_size": 74, "style": "build", "words_per_chunk": 4, "uppercase": false, "color": "#8CFF9E", "highlight_color": "#E8FFE9", "outline": 0, "shadow": 0, "boxed": "line", "box_color": "#0C140E", "active_scale": 100})),
        ("quiet", "Quiet", json!({"fonts": ["Segoe UI", "Helvetica Neue", "Poppins", "DejaVu Sans"], "font_size": 66, "style": "white", "words_per_chunk": 5, "uppercase": false, "outline": 2, "shadow": 3})),
        ("rage", "Rage", json!({"fonts": tall, "font_size": 132, "words_per_chunk": 2, "color": "#FFFFFF", "highlight_color": "#FF2A1F", "outline": 7, "outline_color": "#1A0000", "glow": 16, "glow_color": "#FF2A1F", "motion": "shake", "active_scale": 118})),
        ("sweets", "Sweets", json!({"fonts": heavy, "font_size": 92, "outline": 7, "outline_color": "#3A1140", "shadow": 0, "motion": "bounce", "palette": ["#FF7AC6", "#7AE7FF", "#FFE45C", "#9CFF8A"], "highlight_color": "#FF7AC6"})),
        ("handwritten", "Handwritten", json!({"fonts": ["Segoe Print", "Permanent Marker", "Bradley Hand", "DejaVu Sans"], "font_size": 88, "style": "build", "uppercase": false, "outline": 4, "shadow": 4, "tilt": 3, "highlight_color": "#FFD9A0", "active_scale": 100})),
        ("headline", "Headline", json!({"fonts": ["Georgia", "Times New Roman", "DejaVu Serif"], "font_size": 80, "style": "white", "words_per_chunk": 4, "uppercase": false, "outline": 0, "shadow": 0, "boxed": "line", "box_color": "#B3121D"})),
        ("gold", "Gold", json!({"fonts": ["Georgia", "Times New Roman", "DejaVu Serif"], "font_size": 98, "italic": true, "color": "#FFF3D1", "highlight_color": "#FFC53D", "outline": 4, "outline_color": "#3B2200", "shadow": 3, "glow": 12, "glow_color": "#B36B00", "motion": "rise"})),
    ]
}

// ------------------------------------------------------------------ fonts

/// Font family names inside a .ttf, .otf or .ttc file.
fn families(path: &Path) -> Vec<String> {
    fn read(f: &mut std::fs::File, at: u64, n: usize) -> Option<Vec<u8>> {
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut b = vec![0; n];
        f.read_exact(&mut b).ok()?;
        Some(b)
    }
    let u16_at = |b: &[u8], i: usize| b.get(i..i + 2).map(|x| u16::from_be_bytes([x[0], x[1]]) as usize);
    let u32_at = |b: &[u8], i: usize| b.get(i..i + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]) as u64);
    let one = |f: &mut std::fs::File, at: u64| -> Option<String> {
        let head = read(f, at, 12)?;
        if !matches!(&head[..4], [0, 1, 0, 0] | b"OTTO" | b"true") {
            return None;
        }
        let tables = read(f, at + 12, u16_at(&head, 4)?.min(200) * 16)?;
        let rec = tables.as_chunks::<16>().0.iter().find(|r| &r[..4] == b"name")?;
        let name = read(f, u32_at(rec, 8)?, (u32_at(rec, 12)? as usize).min(200_000))?;
        let (count, strings) = (u16_at(&name, 2)?, u16_at(&name, 4)?);
        let mut best: Option<(u8, String)> = None;
        for i in 0..count {
            let r = name.get(6 + i * 12..18 + i * 12)?;
            let (platform, lang, id, len, off) = (u16_at(r, 0)?, u16_at(r, 4)?, u16_at(r, 6)?, u16_at(r, 8)?, u16_at(r, 10)?);
            if id != 1 {
                continue;
            }
            let Some(raw) = name.get(strings + off..strings + off + len) else { continue };
            let text = if platform == 1 { raw.iter().map(|b| *b as char).collect() } else { String::from_utf16_lossy(&raw.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>()) };
            let rank = if platform == 3 && lang == 0x409 { 3 } else if platform == 3 { 2 } else { 1 };
            if !text.trim().is_empty() && best.as_ref().is_none_or(|b| rank > b.0) {
                best = Some((rank, text.trim().to_string()));
            }
        }
        best.map(|b| b.1)
    };
    let Ok(mut f) = std::fs::File::open(path) else { return Vec::new() };
    let Some(head) = read(&mut f, 0, 12) else { return Vec::new() };
    let starts: Vec<u64> = if &head[..4] == b"ttcf" {
        let n = u32_at(&head, 8).unwrap_or(0).min(64) as usize;
        read(&mut f, 12, n * 4).map(|b| (0..n).filter_map(|i| u32_at(&b, i * 4)).collect()).unwrap_or_default()
    } else {
        vec![0]
    };
    let mut out: Vec<String> = starts.into_iter().filter_map(|s| one(&mut f, s)).collect();
    out.dedup();
    out
}

pub fn fonts_dir() -> PathBuf {
    config::root_dir().join("fonts")
}

fn fonts_in(dirs: &[PathBuf]) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    for d in dirs {
        for e in walkdir::WalkDir::new(d).max_depth(5).into_iter().flatten() {
            if crate::util::has_extension(e.path(), &["ttf", "otf", "ttc"]) {
                for name in families(e.path()) {
                    out.entry(name).or_insert_with(|| e.path().to_path_buf());
                }
            }
        }
    }
    out
}

/// Fonts this computer has. Read once; installing a font means restarting CutLoop, like most apps.
static SYSTEM_FONTS: LazyLock<BTreeMap<String, PathBuf>> = LazyLock::new(|| {
    let home = |rel: &str| std::env::var_os(if cfg!(windows) { "LOCALAPPDATA" } else { "HOME" }).map(|h| PathBuf::from(h).join(rel));
    let mut dirs: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        dirs.push(PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts"));
        dirs.extend(home("Microsoft\\Windows\\Fonts"));
    } else if cfg!(target_os = "macos") {
        dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
        dirs.extend(home("Library/Fonts"));
    } else {
        dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
        dirs.extend([home(".local/share/fonts"), home(".fonts")].into_iter().flatten());
    }
    fonts_in(&dirs)
});

pub fn my_fonts() -> BTreeMap<String, PathBuf> {
    fonts_in(&[fonts_dir()])
}

fn pick_font(want: &[&str], mine: &BTreeMap<String, PathBuf>) -> String {
    want.iter().find(|f| mine.contains_key(**f) || SYSTEM_FONTS.contains_key(**f)).or(want.first()).unwrap_or(&"Arial").to_string()
}

/// Put a font the person added into the subtitle file itself, so it works without being installed.
pub fn with_own_font(ass: String, font: &str) -> String {
    let mine = my_fonts();
    let Some(data) = mine.get(font).and_then(|p| std::fs::read(p).ok()) else { return ass };
    embed_font(&ass, &data)
}

fn embed_font(ass: &str, data: &[u8]) -> String {
    let mut code = String::with_capacity(data.len() * 4 / 3 + data.len() / 60);
    let mut col = 0;
    for c in data.chunks(3) {
        let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..c.len() + 1 {
            code.push((((v >> (18 - 6 * i)) & 63) as u8 + 33) as char);
            col += 1;
            if col == 80 {
                code.push('\n');
                col = 0;
            }
        }
    }
    ass.replacen("\n[Events]", &format!("\n[Fonts]\nfontname: own_0.ttf\n{code}\n\n[Events]"), 1)
}

// ------------------------------------------------------------------ looks

fn mine_dir() -> PathBuf {
    config::root_dir().join("looks")
}

/// Keep only what a look may set, with every value checked.
pub fn clean(v: &Value, id: &str) -> Map<String, Value> {
    let mut full = serde_json::to_value(CaptionStyle::from_value(v)).unwrap_or_default();
    full["look"] = json!(id);
    LOOK_KEYS.iter().map(|k| (k.to_string(), full[*k].clone())).collect()
}

pub struct Look {
    pub id: String,
    pub name: String,
    pub mine: bool,
    pub style: Map<String, Value>,
}

pub fn all() -> Vec<Look> {
    let fonts = my_fonts();
    let mut out: Vec<Look> = mine_files()
        .into_iter()
        .filter_map(|p| {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
            let id = p.file_stem()?.to_str()?.to_string();
            Some(Look { name: v["name"].as_str().unwrap_or(&id).to_string(), style: clean(&v["style"], &id), id, mine: true })
        })
        .collect();
    out.sort_by_key(|l| l.name.to_lowercase());
    out.extend(built_in().into_iter().map(|(id, name, mut v)| {
        let want: Vec<String> = serde_json::from_value(v["fonts"].take()).unwrap_or_default();
        v["font"] = json!(pick_font(&want.iter().map(String::as_str).collect::<Vec<_>>(), &fonts));
        Look { id: id.into(), name: name.into(), mine: false, style: clean(&v, id) }
    }));
    out
}

fn mine_files() -> Vec<PathBuf> {
    std::fs::read_dir(mine_dir()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| crate::util::has_extension(p, &["json"])).collect()
}

/// Dress a set of caption settings in a look. Swearing, on/off and the rest are left alone.
pub fn put_on(captions: &mut Value, look: &Map<String, Value>) {
    if !captions.is_object() {
        *captions = json!({});
    }
    if let Some(c) = captions.as_object_mut() {
        c.remove("one_word_bounce");
        c.extend(look.clone());
    }
}

fn fail(code: StatusCode, m: impl Into<String>) -> Response {
    (code, Json(json!({"ok": false, "error": m.into()}))).into_response()
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    channel: String,
    #[serde(default)]
    clip: String,
}

async fn api_list(Query(q): Query<ListQuery>) -> Response {
    let run = move || {
        let caps = match db::get_clip(&q.clip) {
            Some(c) => c.plan["captions"].clone(),
            None => vault::load_channel_profile(&vault::slugify(&q.channel))["captions"].clone(),
        };
        let now = clean(&caps, caps["look"].as_str().unwrap_or(""));
        let looks = all();
        let same = |l: &Look| {
            let mut a = l.style.clone();
            a.insert("look".into(), now["look"].clone());
            a == now
        };
        // Settings from before looks existed still count as the look they match.
        let current = looks.iter().find(|l| json!(l.id) == now["look"]).or_else(|| looks.iter().find(|l| same(l))).map(|l| l.id.clone());
        let mine = my_fonts();
        let mut fonts: Vec<&String> = mine.keys().chain(SYSTEM_FONTS.keys()).filter(|f| !f.starts_with(['.', '@'])).collect();
        fonts.sort_by_key(|f| (!mine.contains_key(*f), f.to_lowercase()));
        fonts.dedup();
        json!({
            "looks": looks.iter().map(|l| json!({"id": l.id, "name": l.name, "mine": l.mine, "style": l.style})).collect::<Vec<_>>(),
            "current": current, "style": now, "changed": current.as_ref().is_some_and(|c| looks.iter().any(|l| l.id == *c && !same(l))),
            "fonts": fonts, "my_fonts": mine.keys().collect::<Vec<_>>(), "captions_on": caps["enabled"].as_bool().unwrap_or(true),
        })
    };
    match tokio::task::spawn_blocking(run).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct SaveReq {
    #[serde(default)]
    id: String,
    name: String,
    style: Value,
}

fn save(b: SaveReq) -> Result<String, String> {
    let name: String = b.name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect();
    if name.is_empty() {
        return Err("Give it a name first.".into());
    }
    if !b.style.is_object() {
        return Err("That file isn't a caption look.".into());
    }
    std::fs::create_dir_all(mine_dir()).map_err(|e| e.to_string())?;
    let known: Vec<String> = all().into_iter().map(|l| l.id).collect();
    let ours = |id: &str| mine_dir().join(format!("{id}.json")).is_file();
    let id = if !b.id.is_empty() && b.id == vault::slugify(&b.id) && ours(&b.id) {
        b.id
    } else {
        let base = format!("my-{}", vault::slugify(&name));
        (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|i| !known.contains(i)).unwrap_or(base)
    };
    let body = serde_json::to_string_pretty(&json!({"cutloop_look": 1, "name": name, "style": clean(&b.style, &id)})).map_err(|e| e.to_string())?;
    std::fs::write(mine_dir().join(format!("{id}.json")), body).map_err(|e| e.to_string())?;
    Ok(id)
}

async fn api_save(Json(b): Json<SaveReq>) -> Response {
    match save(b) {
        Ok(id) => Json(json!({"ok": true, "id": id})).into_response(),
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

async fn api_delete(AxPath(id): AxPath<String>) -> Response {
    let file = mine_dir().join(format!("{}.json", vault::slugify(&id)));
    match std::fs::remove_file(&file) {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(_) => fail(StatusCode::NOT_FOUND, "Only looks you made can be deleted."),
    }
}

/// A look as a small file to send to a friend.
async fn api_file(AxPath(id): AxPath<String>) -> Response {
    let Some(l) = all().into_iter().find(|l| l.id == id) else { return fail(StatusCode::NOT_FOUND, "That look is gone.") };
    let body = serde_json::to_string_pretty(&json!({"cutloop_look": 1, "name": l.name, "style": l.style})).unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/json".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}.look.json\"", vault::slugify(&l.name)))], body).into_response()
}

#[derive(Deserialize)]
struct UseReq {
    #[serde(default)]
    channel: String,
    /// Re-make this clip with it.
    #[serde(default)]
    clip: String,
    /// Start every new clip with it.
    #[serde(default)]
    always: bool,
    look: String,
}

async fn api_use(Json(b): Json<UseReq>) -> Response {
    let Some(look) = all().into_iter().find(|l| l.id == b.look) else { return fail(StatusCode::NOT_FOUND, "That look is gone.") };
    let clip = if b.clip.is_empty() { None } else { db::get_clip(&b.clip) };
    if !b.clip.is_empty() && clip.is_none() {
        return fail(StatusCode::NOT_FOUND, "That clip is gone.");
    }
    if b.always {
        let ch = clip.as_ref().map(|c| c.channel_slug.clone()).unwrap_or_else(|| vault::slugify(&b.channel));
        if ch.is_empty() {
            return fail(StatusCode::BAD_REQUEST, "Pick a channel first.");
        }
        vault::ensure_channel_vault(&ch, &ch, "General", "vod_clip", &[], "full_action");
        let mut prof = vault::load_channel_profile(&ch);
        put_on(&mut prof["captions"], &look.style);
        if let Err(e) = vault::save_channel_profile(&ch, &prof) {
            return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    let mut job = None;
    if let Some(c) = clip {
        let mut caps = c.plan["captions"].clone();
        put_on(&mut caps, &look.style);
        caps["enabled"] = json!(true);
        if caps == c.plan["captions"] {
            return Json(json!({"ok": true, "job_id": null})).into_response();
        }
        match jobs::enqueue("manual_edit", &c.channel_slug, &c.id, json!({"clip_id": c.id, "captions": caps, "note": format!("caption look: {}", look.name)})).await {
            Ok(j) => job = Some(j.id),
            Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        }
    }
    Json(json!({"ok": true, "job_id": job})).into_response()
}

async fn api_add_font(mut form: Multipart) -> Response {
    if let Ok(Some(field)) = form.next_field().await {
        let name = crate::util::sanitize_filename(field.file_name().unwrap_or("font.ttf"));
        if !crate::util::has_extension(Path::new(&name), &["ttf", "otf"]) {
            return fail(StatusCode::BAD_REQUEST, "Font files end in .ttf or .otf");
        }
        let Ok(data) = field.bytes().await else { return fail(StatusCode::BAD_REQUEST, "That file didn't arrive in one piece. Try again.") };
        if data.len() > 30_000_000 {
            return fail(StatusCode::BAD_REQUEST, "That font is over 30 MB.");
        }
        if let Err(e) = std::fs::create_dir_all(fonts_dir()) {
            return fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        let part = fonts_dir().join(format!("{name}.part"));
        let _ = std::fs::write(&part, &data);
        let Some(family) = families(&part).into_iter().next() else {
            let _ = std::fs::remove_file(&part);
            return fail(StatusCode::BAD_REQUEST, "That isn't a font CutLoop can read.");
        };
        if let Err(e) = std::fs::rename(&part, fonts_dir().join(&name)) {
            return fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        return Json(json!({"ok": true, "font": family})).into_response();
    }
    fail(StatusCode::BAD_REQUEST, "No file arrived.")
}

// ------------------------------------------------------------------ previews

#[derive(Deserialize)]
struct PreviewQuery {
    #[serde(default)]
    look: String,
    /// Settings as JSON, for the look being made right now.
    #[serde(default)]
    style: String,
    #[serde(default)]
    channel: String,
}

const PREVIEW_SEC: f64 = 3.0;

fn preview_words() -> Vec<Word> {
    [("No", 0.0, 0.28), ("way", 0.28, 0.55), ("he", 0.55, 0.72), ("just", 0.72, 0.98), ("won", 0.98, 1.4), ("with", 1.55, 1.75), ("one", 1.75, 2.0), ("health", 2.0, 2.35), ("left!", 2.35, 2.75)]
        .map(|(t, s, e)| Word { start: s, end: e, text: t.into() })
        .into()
}

static PREVIEW_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(3));
static MAKING: LazyLock<Mutex<u64>> = LazyLock::new(|| Mutex::new(0));

/// A picture from one of the channel's own streams, if one was already made for the wall.
fn backdrop(channel: &str) -> Option<PathBuf> {
    let dir = crate::harvester::vod_dir(&vault::slugify(channel)).join("frames");
    let newest = |d: &Path, want_dir: bool| {
        std::fs::read_dir(d).ok()?.flatten().filter(|e| e.path().is_dir() == want_dir && (want_dir || crate::util::has_extension(&e.path(), &["jpg"]))).max_by_key(|e| e.file_name()).map(|e| e.path())
    };
    newest(&newest(&dir, true)?, false)
}

pub async fn preview(style: &CaptionStyle, back: Option<PathBuf>) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};
    let mut st = style.clone();
    st.safe_y_px = 300;
    let ass = with_own_font(captions::build_ass_on(&preview_words(), &st, 600), &st.font);
    let mut h = Sha256::new();
    h.update(ass.as_bytes());
    h.update(back.as_ref().map(|b| b.to_string_lossy().to_string()).unwrap_or_default());
    let key: String = h.finalize().iter().take(12).map(|b| format!("{b:02x}")).collect();
    let dir = config::data_dir().join("cache").join("looks");
    let file = dir.join(format!("{key}.mp4"));
    if file.is_file() {
        return Ok(file);
    }
    let _permit = PREVIEW_SLOTS.acquire().await.map_err(|e| e.to_string())?;
    tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
    let n = {
        let mut n = MAKING.lock().unwrap_or_else(|p| p.into_inner());
        *n += 1;
        *n
    };
    let (sub, tmp) = (format!("p{n}.ass"), format!("p{n}.mp4"));
    tokio::fs::write(dir.join(&sub), ass).await.map_err(|e| e.to_string())?;
    let mut cmd = crate::util::tokio_cmd("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-threads", "2"]);
    let look = "scale=540:300:force_original_aspect_ratio=increase,crop=540:300,eq=brightness=-0.06";
    match &back {
        Some(b) => cmd.args(["-loop", "1", "-framerate", "25", "-t", &PREVIEW_SEC.to_string(), "-i"]).arg(b),
        None => cmd.args(["-f", "lavfi", "-t", &PREVIEW_SEC.to_string(), "-i", "color=c=0x4a2a42:s=540x300:r=25"]),
    };
    let out = cmd
        .args(["-vf", &format!("{look},ass={sub},format=yuv420p"), "-an", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "24", "-movflags", "+faststart", &tmp])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await;
    let _ = tokio::fs::remove_file(dir.join(&sub)).await;
    let out = out.map_err(|_| "Previews need the video engine (FFmpeg).".to_string())?;
    if !out.status.success() {
        let _ = tokio::fs::remove_file(dir.join(&tmp)).await;
        return Err(String::from_utf8_lossy(&out.stderr).chars().take(300).collect());
    }
    tidy_cache(&dir);
    // Two of the same at once: whichever finished first is fine.
    if let Err(e) = tokio::fs::rename(dir.join(&tmp), &file).await {
        let _ = tokio::fs::remove_file(dir.join(&tmp)).await;
        if !file.is_file() {
            return Err(e.to_string());
        }
    }
    Ok(file)
}

/// Dragging a slider makes many previews; keep the newest couple of hundred.
fn tidy_cache(dir: &Path) {
    let mut files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).filter(|f| f.1.file_name().is_some_and(|n| n.len() > 20)).collect();
    if files.len() > 260 {
        files.sort();
        for (_, p) in files.iter().take(files.len() - 200) {
            let _ = std::fs::remove_file(p);
        }
    }
}

async fn api_preview(headers: HeaderMap, Query(q): Query<PreviewQuery>) -> Response {
    let style = if q.style.is_empty() {
        match all().into_iter().find(|l| l.id == q.look) {
            Some(l) => Value::Object(l.style),
            None => return fail(StatusCode::NOT_FOUND, "That look is gone."),
        }
    } else {
        match serde_json::from_str::<Value>(&q.style) {
            Ok(v) if q.style.len() < 4000 => v,
            _ => return fail(StatusCode::BAD_REQUEST, "Those settings didn't make sense."),
        }
    };
    match preview(&CaptionStyle::from_value(&style), backdrop(&q.channel)).await {
        Ok(file) => {
            // In parts when asked for: Safari won't play a video any other way.
            let mut r = crate::server::stream_file(&file, &headers, "video/mp4").await;
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=600"));
            r
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/looks", get(api_list).post(api_save))
        .route("/api/looks/use", post(api_use))
        .route("/api/looks/font", post(api_add_font).layer(axum::extract::DefaultBodyLimit::max(31_000_000)))
        .route("/api/looks/preview", get(api_preview))
        .route("/api/looks/{id}", delete(api_delete))
        .route("/api/looks/{id}/file", get(api_file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_look_is_different_and_keeps_its_settings() {
        let mut seen = Vec::new();
        for (id, name, v) in built_in() {
            assert!(!name.is_empty() && !v["fonts"].as_array().unwrap().is_empty(), "{id}");
            let s = clean(&v, id);
            // Nothing written in a look may be quietly clamped or misspelled.
            for (k, want) in v.as_object().unwrap().iter().filter(|(k, _)| *k != "fonts") {
                let got = &s[k];
                let same = match (got.as_f64(), want.as_f64()) {
                    (Some(a), Some(b)) => (a - b).abs() < 1e-9,
                    _ => got == want || (k == "style" && want == "white" && got == "pure_white"),
                };
                assert!(same, "{id}.{k}: wanted {want}, got {got}");
            }
            let mut shape = s.clone();
            shape.remove("look");
            assert!(!seen.contains(&shape), "{id} looks like another one");
            seen.push(shape);
        }
        assert!(seen.len() >= 16);
    }

    #[test]
    fn the_studio_offers_every_style_a_look_uses() {
        let page = include_str!("../assets/web/index.html");
        let pick = page.split("id=\"edCapStyle\"").nth(1).and_then(|p| p.split("</select>").next()).unwrap();
        for (id, _, v) in built_in() {
            let style = clean(&v, id)["style"].as_str().unwrap().to_string();
            assert!(pick.contains(&format!("value=\"{style}\"")), "{id} is {style}, and a Studio edit would lose that");
        }
    }

    #[test]
    fn a_look_leaves_the_other_caption_settings_alone() {
        let mut caps = json!({"enabled": false, "censor": false, "profanity_extra": ["frick"], "font_size": 50, "glow": 30});
        put_on(&mut caps, &clean(&json!({"font_size": 100}), "x"));
        assert_eq!((&caps["enabled"], &caps["censor"], &caps["profanity_extra"][0]), (&json!(false), &json!(false), &json!("frick")));
        assert_eq!((&caps["font_size"], &caps["glow"], &caps["look"]), (&json!(100), &json!(0.0), &json!("x")), "leftovers from the last look are gone");
    }

    #[test]
    fn reads_font_names_from_this_computer() {
        if cfg!(windows) {
            assert!(SYSTEM_FONTS.contains_key("Arial Black") && SYSTEM_FONTS.contains_key("Impact"), "{:?}", SYSTEM_FONTS.len());
        }
        let d = tempfile::tempdir().unwrap();
        let junk = d.path().join("a.ttf");
        std::fs::write(&junk, b"not a font at all, sorry").unwrap();
        assert!(families(&junk).is_empty());
        std::fs::write(&junk, b"\0\x01\0\0\xff\xff").unwrap();
        assert!(families(&junk).is_empty(), "a cut-off file is not a crash");
    }

    #[test]
    fn packs_a_font_the_way_subtitle_files_expect() {
        let out = embed_font("[Script Info]\n\n[Events]\nx", &[0, 0, 0, 255, 255, 255, 1]);
        assert!(out.contains("[Fonts]\nfontname: own_0.ttf\n!!!!````!1\n"), "{out}");
        assert!(out.ends_with("[Events]\nx"));
        assert!(embed_font("\n[Events]", &[7; 600]).lines().all(|l| l.len() <= 80));
        // A name added afterwards must not land inside the font.
        let st = CaptionStyle::default();
        let both = crate::extras::with_name(&embed_font(&captions::build_ass(&[], &st), &[9; 100]), "@x", &json!({}), 5.0, &st);
        let both = captions::with_opener(&both, "Watch this", 2.0, &st);
        let at = |s: &str| both.find(s).unwrap_or_else(|| panic!("{s} is missing: {both}"));
        assert!(at("[V4+ Styles]") < at("Style: Name") && at("Style: Name") < at("Style: Default") && at("Style: Opener") < at("Style: Default") && at("Style: Default") < at("[Fonts]") && at("[Fonts]") < at("[Events]"));
    }
}
