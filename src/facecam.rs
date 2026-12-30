//! Finds the streamer's face, and frames clips around it.
//!
//! The camera moves around during a stream, so this looks at the moment being clipped rather than
//! guessing one spot for the whole video. On Windows the faces come from the face finder built into
//! the system. Elsewhere a vision model can be asked, and a box drawn by hand always wins.

use crate::util::tokio_cmd;
use crate::{db, harvester, vault, wall};
use axum::extract::{Path as AxPath, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// Part of the picture, as fractions of its width and height.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Area {
    pub fn valid(&self) -> bool {
        [self.x, self.y, self.w, self.h].iter().all(|v| v.is_finite()) && self.x >= -0.001 && self.y >= -0.001 && self.w >= 0.03 && self.h >= 0.03 && self.x + self.w <= 1.001 && self.y + self.h <= 1.001
    }
    fn mid(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

const FRAME_W: u32 = 1280;

/// Stills spread over a stretch of video. Returns how many were made.
async fn stills(src: &Path, start: f64, end: f64, n: usize, dir: &Path) -> usize {
    let mut set = tokio::task::JoinSet::new();
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(3));
    for i in 0..n {
        let t = start + (end - start) * (i as f64 + 0.5) / n as f64;
        let (src, out, slots) = (src.to_path_buf(), dir.join(format!("f{i:02}.jpg")), slots.clone());
        set.spawn(async move {
            let _p = slots.acquire_owned().await;
            tokio_cmd("ffmpeg")
                .args(["-y", "-hide_banner", "-loglevel", "error", "-threads", "2", "-ss", &format!("{t:.2}"), "-i"])
                .arg(&src)
                .args(["-frames:v", "1", "-vf", &format!("scale={FRAME_W}:-2"), "-q:v", "3"])
                .arg(&out)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .is_ok_and(|o| o.status.success())
                && out.is_file()
        });
    }
    let mut made = 0;
    while let Some(r) = set.join_next().await {
        made += r.unwrap_or(false) as usize;
    }
    made
}

/// `Windows.Media.FaceAnalysis` over every still in a folder; prints `name x y w h` in pixels.
const WINDOWS_FACES: &str = "$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Runtime.WindowsRuntime; \
$null=[Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime]; \
$null=[Windows.Graphics.Imaging.BitmapDecoder,Windows.Graphics.Imaging,ContentType=WindowsRuntime]; \
$null=[Windows.Graphics.Imaging.SoftwareBitmap,Windows.Graphics.Imaging,ContentType=WindowsRuntime]; \
$null=[Windows.Media.FaceAnalysis.FaceDetector,Windows.Media.FaceAnalysis,ContentType=WindowsRuntime]; \
$as=([System.WindowsRuntimeSystemExtensions].GetMethods()|?{$_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'})[0]; \
function Wait-Op($op,$t){$k=$as.MakeGenericMethod($t).Invoke($null,@($op));$k.Wait()|Out-Null;$k.Result}; \
$d=Wait-Op ([Windows.Media.FaceAnalysis.FaceDetector]::CreateAsync()) ([Windows.Media.FaceAnalysis.FaceDetector]); \
foreach($p in Get-ChildItem -LiteralPath $env:CUTLOOP_FACES -Filter *.jpg){ \
$f=Wait-Op ([Windows.Storage.StorageFile]::GetFileFromPathAsync($p.FullName)) ([Windows.Storage.StorageFile]); \
$s=Wait-Op ($f.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream]); \
$c=Wait-Op ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($s)) ([Windows.Graphics.Imaging.BitmapDecoder]); \
$b=Wait-Op ($c.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap]); \
$g=[Windows.Graphics.Imaging.SoftwareBitmap]::Convert($b,[Windows.Graphics.Imaging.BitmapPixelFormat]::Gray8); \
$r=Wait-Op ($d.DetectFacesAsync($g)) ([System.Collections.Generic.IList[Windows.Media.FaceAnalysis.DetectedFace]]); \
foreach($x in $r){$o=$x.FaceBox;\"$($p.Name) $($o.X) $($o.Y) $($o.Width) $($o.Height) $($b.PixelWidth) $($b.PixelHeight)\"}; $s.Dispose()}";

fn parse_faces(text: &str) -> Vec<(usize, Area)> {
    text.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            let frame = p.first()?.trim_start_matches('f').trim_end_matches(".jpg").parse().ok()?;
            let n: Vec<f64> = p[1..].iter().filter_map(|v| v.parse().ok()).collect();
            let [x, y, w, h, fw, fh] = n[..] else { return None };
            (fw > 0.0 && fh > 0.0).then_some((frame, Area { x: x / fw, y: y / fh, w: w / fw, h: h / fh }))
        })
        .collect()
}

async fn windows_faces(dir: &Path) -> Result<Vec<(usize, Area)>, String> {
    let run = tokio_cmd("powershell").args(["-NoProfile", "-NonInteractive", "-Command", WINDOWS_FACES]).env("CUTLOOP_FACES", crate::util::absolute(dir)).stdin(Stdio::null()).kill_on_drop(true).output();
    match tokio::time::timeout(Duration::from_secs(40), run).await {
        Ok(Ok(o)) if o.status.success() => Ok(parse_faces(&String::from_utf8_lossy(&o.stdout))),
        Ok(Ok(o)) => Err(format!("The Windows face finder failed: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>())),
        Ok(Err(e)) => Err(format!("The Windows face finder didn't start: {e}")),
        Err(_) => Err("The Windows face finder took too long.".into()),
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// The face that keeps turning up in the same place. Game characters come and go.
fn settle(faces: &[(usize, Area)], frames: usize) -> Option<Area> {
    let near = |a: &Area, b: &Area| {
        let ((ax, ay), (bx, by)) = (a.mid(), b.mid());
        (ax - bx).abs() < 0.10 && (ay - by).abs() < 0.16 && (0.55..1.8).contains(&(a.w / b.w))
    };
    let group = |seed: &Area| -> Vec<&(usize, Area)> { faces.iter().filter(|f| near(seed, &f.1)).collect() };
    let seen = |g: &[&(usize, Area)]| g.iter().map(|f| f.0).collect::<std::collections::HashSet<_>>().len();
    let best = faces.iter().map(|f| group(&f.1)).max_by(|a, b| (seen(a), a.iter().map(|f| f.1.w).sum::<f64>()).partial_cmp(&(seen(b), b.iter().map(|f| f.1.w).sum::<f64>())).unwrap_or(std::cmp::Ordering::Equal))?;
    if seen(&best) < (frames as f64 * 0.3).ceil().max(2.0) as usize {
        return None;
    }
    let m = |f: fn(&Area) -> f64| median(best.iter().map(|b| f(&b.1)).collect());
    let (w, h) = (m(|a| a.w), m(|a| a.h));
    Some(Area { x: m(|a| a.mid().0) - w / 2.0, y: m(|a| a.mid().1) - h / 2.0, w, h })
}

/// Edges of a camera window around the face, where there are any: `(left, top, right, bottom)`.
/// An edge counts when it sits on the same line of pixels in nearly every still.
fn window_edges(dir: &Path, face: &Area) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
    let imgs: Vec<image::GrayImage> = (0..12).filter_map(|i| image::open(dir.join(format!("f{i:02}.jpg"))).ok()).map(|i| i.resize(480, 480, image::imageops::FilterType::Triangle).to_luma8()).collect();
    let Some(first) = imgs.first() else { return (None, None, None, None) };
    let (w, h) = first.dimensions();
    if imgs.len() < 3 || imgs.iter().any(|i| i.dimensions() != (w, h)) {
        return (None, None, None, None);
    }
    let (wf, hf) = (w as f64, h as f64);
    // Share of pixels along a line that jump in brightness, in most stills.
    let line = |vertical: bool, at: u32, from: u32, to: u32| -> f64 {
        let hits = (from..to)
            .filter(|&k| {
                let n = imgs
                    .iter()
                    .filter(|im| {
                        let (a, b) = if vertical { (im.get_pixel(at - 1, k)[0], im.get_pixel(at + 1, k)[0]) } else { (im.get_pixel(k, at - 1)[0], im.get_pixel(k, at + 1)[0]) };
                        a.abs_diff(b) > 14
                    })
                    .count();
                n * 10 >= imgs.len() * 7
            })
            .count();
        hits as f64 / (to - from).max(1) as f64
    };
    let px = |v: f64, max: f64| (v * max).clamp(1.0, max - 2.0) as u32;
    let (x0, x1, y0, y1) = (px(face.x, wf), px(face.x + face.w, wf), px(face.y, hf), px(face.y + face.h, hf));
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return (None, None, None, None);
    }
    let reach_x = ((x1 - x0) as f64 * 3.2) as u32;
    let reach_y = ((y1 - y0) as f64 * 2.4) as u32;
    let find = |vertical: bool, at: Vec<u32>, a: u32, b: u32| at.into_iter().find(|&p| line(vertical, p, a, b) >= 0.72);
    let left = find(true, (x0.saturating_sub(reach_x).max(1)..x0).rev().collect(), y0, y1);
    let right = find(true, (x1 + 1..(x1 + reach_x).min(w - 1)).collect(), y0, y1);
    let top = find(false, (y0.saturating_sub(reach_y).max(1)..y0).rev().collect(), x0, x1);
    let bottom = find(false, (y1 + 1..(y1 + reach_y).min(h - 1)).collect(), x0, x1);
    (left.map(|v| (v + 1) as f64 / wf), top.map(|v| (v + 1) as f64 / hf), right.map(|v| (v - 1) as f64 / wf), bottom.map(|v| (v - 1) as f64 / hf))
}

/// Ask the vision model where the camera is. Slower, and only where the system has no face finder.
async fn model_box(dir: &Path) -> Result<Option<Area>, String> {
    use base64::Engine;
    let ep = crate::router::vision_endpoint(None);
    let mut found = Vec::new();
    for i in [1, 4] {
        let Ok(jpg) = tokio::fs::read(dir.join(format!("f{i:02}.jpg"))).await else { return Err("Couldn't take pictures from that part of the video.".into()) };
        let (w, h) = image::load_from_memory(&jpg).map(|i| (i.width() as f64, i.height() as f64)).map_err(|e| e.to_string())?;
        let url = format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(&jpg));
        let ask = format!("This {w}x{h} picture is from a live stream. Find the real person on the webcam (not a game character). Reply with JSON only: {{\"face\": [x1, y1, x2, y2]}} with the pixel box around their face, or {{\"face\": null}} if there is no webcam.");
        let msgs = json!([{"role": "user", "content": [{"type": "image_url", "image_url": {"url": url}}, {"type": "text", "text": ask}]}]);
        let Ok(Ok((v, _))) = tokio::time::timeout(Duration::from_secs(90), crate::router::chat_json(msgs, &ep, 0.0, None)).await else { return Err("The vision model didn't answer.".into()) };
        let n: Vec<f64> = v["face"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
        if let [x1, y1, x2, y2] = n[..] {
            let a = Area { x: x1 / w, y: y1 / h, w: (x2 - x1) / w, h: (y2 - y1) / h };
            if a.valid() && a.w < 0.6 {
                found.push((i, a));
            }
        }
    }
    // Both pictures have to agree, or it's a guess.
    Ok(settle(&found, 2))
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Found {
    /// What to show in the face half of a clip.
    pub cam: Area,
    pub face: Area,
    /// The camera is the whole picture, like in a chatting or outdoor stream.
    pub big: bool,
}

/// Look for the streamer between two times. An error means the search itself didn't work, which
/// says nothing about whether there's a face.
pub async fn look(src: &Path, start: f64, end: f64) -> Result<Option<Found>, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let n = stills(src, start, end, 8, dir.path()).await;
    if n < 2 {
        return Err("Couldn't take pictures from that part of the video.".into());
    }
    let face = if cfg!(windows) { settle(&windows_faces(dir.path()).await?, n) } else { model_box(dir.path()).await? };
    let Some(face) = face else { return Ok(None) };
    let d = dir.path().to_path_buf();
    let edges = tokio::task::spawn_blocking(move || window_edges(&d, &face)).await.unwrap_or_default();
    let shape = image::image_dimensions(dir.path().join("f00.jpg")).map(|(w, h)| w as f64 / h as f64).unwrap_or(16.0 / 9.0);
    Ok(Some(frame_face(face, edges, shape)))
}

type Edges = (Option<f64>, Option<f64>, Option<f64>, Option<f64>);

/// Head and shoulders around a face, kept inside the camera window. `shape` is video width / height.
fn frame_face(face: Area, (l, t, r, b): Edges, shape: f64) -> Found {
    let (cx, cy) = face.mid();
    let close = (0.25..0.75).contains(&cx) && cy < 0.56 && face.h > 0.2 && l.is_none() && r.is_none();
    // One edge can be a door or a shelf behind the person. Two make a window.
    let window = [l, t, r, b].iter().flatten().count() >= 2;
    let (l, t, r, b) = (l.unwrap_or(0.0), t.unwrap_or(0.0), r.unwrap_or(1.0), b.unwrap_or(1.0));
    // 4:3 looks right on top of the game. Shrink it, never stretch it, when the window is smaller.
    let ratio = 4.0 / 3.0 / shape;
    let mut w = (face.w * 2.9).min(r - l);
    let mut h = w / ratio;
    if h > b - t {
        h = b - t;
        w = h * ratio;
    }
    let x = (cx - w / 2.0).clamp(l, (r - w).max(l));
    let y = (cy - h * 0.46).clamp(t, (b - h).max(t));
    let cam = Area { x, y, w, h };
    // Further away from a full-screen camera, a split would show the same person twice: once on top
    // and once more in the game half. A cut-out camera has no edges either, but it sits low.
    let (_, game) = halves(cam, shape, 1.0);
    let twice = !window && cy < 0.56 && (game.x..game.x + game.w).contains(&cx) && (game.y..game.y + game.h).contains(&cy);
    Found { cam, face, big: close || twice }
}

/// The two halves of a split clip: how much of the height the camera gets, and what's shown below it.
fn halves(c: Area, w: f64, h: f64) -> (f64, Area) {
    let ratio = ((1080.0 * (c.h * h) / (c.w * w)) / 1920.0).clamp(0.24, 0.55);
    // The biggest piece of the game that fits below, nudged off the camera if that's cheap.
    let game = 1080.0 / (1920.0 * (1.0 - ratio));
    let gw = (h * game).min(w) / w;
    let gh = (w * gw / game / h).min(1.0);
    let mid = (1.0 - gw) / 2.0;
    let covered = |x: f64| ((x + gw).min(c.x + c.w) - x.max(c.x)).max(0.0);
    let spots = [mid, (c.x + c.w).min(1.0 - gw), (c.x - gw).max(0.0)];
    let gx = spots.into_iter().filter(|x| (x - mid).abs() <= 0.16).min_by(|a, b| (covered(*a) + (a - mid).abs() * 0.4).total_cmp(&(covered(*b) + (b - mid).abs() * 0.4))).unwrap_or(mid);
    (ratio, Area { x: gx, y: (1.0 - gh) / 2.0, w: gw, h: gh })
}

// ------------------------------------------------------------------ shapes

/// Shapes a clip can have. `auto` picks one from what's on screen.
pub const SHAPES: &[&str] = &["auto", "split_facecam", "full_facecam", "fit", "full_action"];

/// Turn a shape and what was found into the crop settings the renderer reads.
pub fn compose(shape: &str, found: Option<Found>, by_hand: Option<Area>, w: f64, h: f64) -> Value {
    let cam = by_hand.or(found.map(|f| f.cam));
    let big = by_hand.is_none() && found.is_some_and(|f| f.big);
    let shape = match shape {
        "auto" if big => "full_facecam",
        "auto" if cam.is_some() => "split_facecam",
        "auto" => "full_action",
        s => s,
    };
    let px = |a: Area| json!({"x": (a.x * w).round(), "y": (a.y * h).round(), "w": (a.w * w).round(), "h": (a.h * h).round()});
    let mut comp = match (shape, cam) {
        ("split_facecam", Some(c)) => {
            let (ratio, game) = halves(c, w, h);
            json!({"mode": "split_facecam", "split_ratio_top": (ratio * 1000.0).round() / 1000.0, "facecam_crop": px(c), "gameplay_crop": px(game), "cam": c})
        }
        ("full_facecam", Some(_)) if big => {
            // A tall slice of the whole picture, centred on the face.
            let slice = (h * 9.0 / 16.0 / w).min(1.0);
            let cx = found.map(|f| f.face.mid().0).unwrap_or(0.5);
            json!({"mode": "full_facecam", "focus_x": if slice < 1.0 { (((cx - slice / 2.0) / (1.0 - slice)).clamp(0.0, 1.0) * 1000.0).round() / 1000.0 } else { 0.5 }})
        }
        // A small camera blown up to a full screen is mush, so it sits on a soft copy of itself.
        ("full_facecam", Some(c)) => json!({"mode": "fit", "fit_crop": px(c), "cam": c}),
        ("fit", _) => json!({"mode": "fit"}),
        (s @ ("split_facecam" | "full_facecam"), None) => json!({"mode": if s == "split_facecam" { "full_action" } else { s }, "no_face": true}),
        _ => json!({"mode": "full_action"}),
    };
    // So a later change of shape knows this box was drawn, and doesn't go looking again.
    if by_hand.is_some() && comp["cam"].is_object() {
        comp["by_hand"] = json!(true);
    }
    comp
}

/// The box a clip is using now, if a person drew it.
fn drawn(plan: &Value) -> Option<Area> {
    let c = &plan["composition"];
    if c["by_hand"] != json!(true) {
        return None;
    }
    serde_json::from_value::<Area>(c["cam"].clone()).ok().filter(Area::valid)
}

fn remembered(channel: &str, creator: &str) -> Option<Area> {
    kept_for(&vault::load_channel_profile(channel)["layout"]["cams"], creator)
}

fn kept_for(cams: &Value, creator: &str) -> Option<Area> {
    if creator.is_empty() {
        return None;
    }
    // Older boxes are under a shortened name. Everybody whose name had no plain letters
    // shared "channel", so that one could be anybody's.
    let short = vault::slugify(creator);
    let old = if creator.is_ascii() && short != "channel" { &cams[&short] } else { &Value::Null };
    [&cams[creator], old].into_iter().find_map(|a| serde_json::from_value::<Area>(a.clone()).ok().filter(Area::valid))
}

/// What to remember a streamer by, in any alphabet. Empty when nobody knows whose stream it is, and
/// then nothing may be remembered.
pub fn streamer(vod: &db::VodRecord) -> String {
    vod.signals["creator"].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Keep a hand-drawn box for this streamer, for moments where no face can be found.
pub fn remember(vod: &db::VodRecord, a: &Area) {
    let who = streamer(vod);
    if who.is_empty() || !a.valid() {
        return;
    }
    let mut p = vault::load_channel_profile(&vod.channel_slug);
    if !p["layout"].is_object() {
        p["layout"] = json!({});
    }
    if !p["layout"]["cams"].is_object() {
        p["layout"]["cams"] = json!({});
    }
    p["layout"]["cams"][&who] = json!(a);
    let _ = vault::save_channel_profile(&vod.channel_slug, &p);
}

type Seen = HashMap<(String, i64, i64), Option<Found>>;
static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub async fn look_once(src: &Path, start: f64, end: f64) -> Option<Found> {
    let key = (src.to_string_lossy().to_string(), (start * 2.0) as i64, (end * 2.0) as i64);
    if let Some(f) = SEEN.lock().unwrap_or_else(|p| p.into_inner()).get(&key) {
        return *f;
    }
    let f = match look(src, start, end).await {
        Ok(f) => f,
        // Not remembered, so trying again really looks again.
        Err(e) => {
            tracing::warn!(error = %e, "could not look for a face");
            return None;
        }
    };
    let mut g = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    if g.len() > 400 {
        g.clear();
    }
    g.insert(key, f);
    f
}

/// Work out the crop for one clip. `vod` gives the remembered box for its streamer.
pub async fn shape_clip(src: &Path, start: f64, end: f64, shape: &str, by_hand: Option<Area>, vod: Option<&db::VodRecord>) -> Value {
    let s2 = src.to_path_buf();
    let (w, h) = tokio::task::spawn_blocking(move || crate::probes::picture_size(&s2)).await.ok().flatten().unwrap_or((1920.0, 1080.0));
    // Already upright: there's nothing to split.
    if w <= h * 0.8 {
        return json!({"mode": "full_action"});
    }
    let by_hand = by_hand.filter(Area::valid);
    let wants_face = matches!(shape, "auto" | "split_facecam" | "full_facecam");
    let found = if wants_face && by_hand.is_none() { look_once(src, start, end).await } else { None };
    // A remembered box is only a stand-in when the person asked for the face themselves.
    let by_hand = by_hand.or_else(|| if found.is_none() && wants_face && shape != "auto" { vod.and_then(|v| remembered(&v.channel_slug, &streamer(v))) } else { None });
    compose(shape, found, by_hand, w, h)
}

fn fail(code: StatusCode, m: impl Into<String>) -> Response {
    (code, Json(json!({"ok": false, "error": m.into()}))).into_response()
}

#[derive(Deserialize)]
struct CamQuery {
    vod_id: String,
    start: f64,
    end: f64,
}

async fn api_cam(Query(q): Query<CamQuery>) -> Response {
    let Some(vod) = db::get_vod(&q.vod_id) else { return fail(StatusCode::NOT_FOUND, "That stream is gone") };
    if !(q.start.is_finite() && q.end.is_finite()) || q.end <= q.start || q.end - q.start > 1200.0 {
        return fail(StatusCode::BAD_REQUEST, "That isn't a valid part of the stream");
    }
    let found = look_once(Path::new(&vod.source_path), q.start.max(0.0), q.end).await;
    let kept = if found.is_none() { remembered(&vod.channel_slug, &streamer(&vod)) } else { None };
    Json(json!({
        "box": found.map(|f| f.cam).or(kept), "big": found.is_some_and(|f| f.big),
        "by": if found.is_some() { "found" } else if kept.is_some() { "remembered" } else { "nobody" },
    }))
    .into_response()
}

#[derive(Deserialize)]
struct ShapeReq {
    shape: String,
    #[serde(default)]
    cam: Option<Area>,
}

/// Give a finished clip another shape.
async fn api_shape(AxPath(id): AxPath<String>, Json(b): Json<ShapeReq>) -> Response {
    let clip = match wall::to_change(&id) {
        Ok(c) => c,
        Err((code, m)) => return fail(code, m),
    };
    if !SHAPES.contains(&b.shape.as_str()) {
        return fail(StatusCode::BAD_REQUEST, "Pick a shape first.");
    }
    if !Path::new(&clip.source_path).is_file() {
        return fail(StatusCode::CONFLICT, wall::VIDEO_GONE);
    }
    let cuts = clip.plan["cuts"].as_array().cloned().unwrap_or_default();
    let start = cuts.iter().filter_map(|c| c["start"].as_f64()).fold(f64::MAX, f64::min);
    let end = cuts.iter().filter_map(|c| c["end"].as_f64()).fold(0.0, f64::max);
    let vod = clip.plan["source_vod"]["vod_id"].as_str().and_then(db::get_vod);
    if let (Some(v), Some(a)) = (&vod, &b.cam) {
        remember(v, a);
    }
    let wants_cam = matches!(b.shape.as_str(), "split_facecam" | "full_facecam");
    let cam = b.cam.or_else(|| if wants_cam { drawn(&clip.plan) } else { None });
    let comp = shape_clip(Path::new(&clip.source_path), start.min(end), end, &b.shape, cam, vod.as_ref()).await;
    if comp["no_face"] == json!(true) {
        return fail(StatusCode::CONFLICT, "I can't see a face in this clip. Draw a box around the camera and I'll use that.");
    }
    match wall::change(&clip, json!({"composition": comp, "note": "new shape"})).await {
        Ok(j) => Json(json!({"ok": true, "job_id": j})).into_response(),
        Err((code, m)) => fail(code, m),
    }
}

pub fn routes() -> Router {
    Router::new().route("/api/wall/cam", get(api_cam)).route("/api/clips/{id}/shape", post(api_shape))
}

/// `cutloop face <video> <start> <end>`: what the finder sees, for checking it by hand.
pub async fn command(args: &[String]) -> Result<String, String> {
    let [file, start, end, ..] = args else { return Err("Use it like this: cutloop face video.mp4 60 90".into()) };
    let (Ok(s), Ok(e)) = (start.parse::<f64>(), end.parse::<f64>()) else { return Err("The two times are in seconds.".into()) };
    let p = Path::new(file);
    if !p.is_file() {
        return Err(format!("There's no file called {file}"));
    }
    let _ = harvester::vod_dir("x");
    let f = look(p, s, e).await?;
    let (w, h) = crate::probes::picture_size(p).unwrap_or((1920.0, 1080.0));
    Ok(serde_json::to_string_pretty(&json!({"found": f, "shape": compose("auto", f, None, w, h)})).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(x: f64, y: f64, w: f64, h: f64) -> Area {
        Area { x, y, w, h }
    }

    #[test]
    fn reads_the_face_list() {
        let f = parse_faces("f02.jpg 90 450 138 195 1280 720\r\njunk\nf11.jpg 1 2 3\n");
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].0, 2);
        assert!((f[0].1.x - 90.0 / 1280.0).abs() < 1e-9 && (f[0].1.h - 195.0 / 720.0).abs() < 1e-9);
    }

    #[test]
    fn picks_the_face_that_stays_put() {
        let cam = |i: usize| (i, a(0.10 + i as f64 * 0.004, 0.6, 0.11, 0.25));
        // A game character shows up big in two frames, somewhere else each time.
        let mut faces: Vec<_> = [0, 1, 2, 4, 5].map(cam).to_vec();
        faces.extend([(1, a(0.5, 0.2, 0.2, 0.4)), (3, a(0.7, 0.3, 0.2, 0.4))]);
        let got = settle(&faces, 8).unwrap();
        assert!((got.x - 0.108).abs() < 0.01 && (got.w - 0.11).abs() < 1e-9);
        assert!(settle(&faces[5..], 8).is_none(), "one sighting in one place isn't a camera");
        assert!(settle(&[], 8).is_none());
    }

    #[test]
    fn head_and_shoulders_stay_inside_the_picture() {
        for (x, y) in [(0.0, 0.0), (0.02, 0.6), (0.85, 0.7), (0.45, 0.1)] {
            let f = frame_face(a(x, y, 0.12, 0.25), (None, None, None, None), 16.0 / 9.0);
            assert!(f.cam.valid(), "{:?}", f.cam);
            assert!(f.cam.x <= x + 1e-9 && f.cam.x + f.cam.w >= x + 0.12 - 1e-9, "the whole face is in");
        }
        // A camera window in the corner: never show what's outside it.
        let f = frame_face(a(0.08, 0.72, 0.08, 0.16), (None, Some(0.65), Some(0.24), None), 16.0 / 9.0);
        assert!(f.cam.x + f.cam.w <= 0.24 + 1e-9 && f.cam.y >= 0.65 - 1e-9);
        assert!(!f.big);
        assert!(frame_face(a(0.42, 0.2, 0.16, 0.35), (None, None, None, None), 16.0 / 9.0).big);
    }

    #[test]
    fn shapes() {
        let small = frame_face(a(0.12, 0.58, 0.115, 0.25), (None, None, None, None), 16.0 / 9.0);
        let c = compose("auto", Some(small), None, 1920.0, 1080.0);
        assert_eq!(c["mode"], "split_facecam");
        let (face, game) = (&c["facecam_crop"], &c["gameplay_crop"]);
        // Both halves keep their proportions: nobody gets stretched or cut twice.
        let top = c["split_ratio_top"].as_f64().unwrap() * 1920.0;
        assert!((face["w"].as_f64().unwrap() / face["h"].as_f64().unwrap() - 1080.0 / top).abs() < 0.02);
        assert!((game["w"].as_f64().unwrap() / game["h"].as_f64().unwrap() - 1080.0 / (1920.0 - top)).abs() < 0.02);
        assert!(game["x"].as_f64().unwrap() >= 420.0, "the game view moves away from a camera on the left");
        assert!(game["x"].as_f64().unwrap() + game["w"].as_f64().unwrap() <= 1920.5);

        let big = frame_face(a(0.60, 0.2, 0.14, 0.35), (None, None, None, None), 16.0 / 9.0);
        let c = compose("auto", Some(big), None, 1920.0, 1080.0);
        assert_eq!(c["mode"], "full_facecam");
        assert!(c["focus_x"].as_f64().unwrap() > 0.6);

        assert_eq!(compose("auto", None, None, 1920.0, 1080.0)["mode"], "full_action");
        assert_eq!(compose("split_facecam", None, None, 1920.0, 1080.0)["no_face"], true);
        assert_eq!(compose("full_facecam", Some(small), None, 1920.0, 1080.0)["mode"], "fit");
        // Drawn by hand beats found.
        assert_eq!(compose("split_facecam", Some(small), Some(a(0.5, 0.5, 0.25, 0.25)), 1920.0, 1080.0)["facecam_crop"]["x"], 960.0);
    }

    #[test]
    fn nobody_is_shown_twice() {
        let none = (None, None, None, None);
        let mode = |face: Area, edges: Edges| compose("auto", Some(frame_face(face, edges, 16.0 / 9.0)), None, 1920.0, 1080.0)["mode"].as_str().unwrap().to_string();
        // Someone a few steps from a camera that is the whole picture.
        for face in [a(0.45, 0.2, 0.07, 0.14), a(0.45, 0.25, 0.09, 0.19), a(0.62, 0.2, 0.08, 0.142)] {
            assert_eq!(mode(face, none), "full_facecam", "{face:?}");
            assert_eq!(mode(face, (Some(0.4), None, None, None)), "full_facecam", "a door frame isn't a camera window");
            assert_eq!(mode(face, (Some(face.x - 0.05), None, None, Some(face.y + face.h + 0.1))), "split_facecam", "a camera window near the middle");
        }
        // Webcams over a game: cut out and low, and in a corner without an edge anyone could find.
        for face in [a(0.64, 0.68, 0.08, 0.142), a(0.45, 0.72, 0.09, 0.19), a(0.06, 0.08, 0.08, 0.15), a(0.86, 0.1, 0.08, 0.15)] {
            assert_eq!(mode(face, none), "split_facecam", "{face:?}");
        }
        // Asked for by name, it's still a split.
        let far = frame_face(a(0.45, 0.2, 0.07, 0.14), none, 16.0 / 9.0);
        assert_eq!(compose("split_facecam", Some(far), None, 1920.0, 1080.0)["mode"], "split_facecam");
    }

    #[test]
    fn only_a_drawn_box_is_kept_for_the_next_shape() {
        let small = frame_face(a(0.12, 0.58, 0.115, 0.25), (None, None, None, None), 16.0 / 9.0);
        let mine = a(0.5, 0.5, 0.25, 0.25);
        for shape in ["split_facecam", "full_facecam"] {
            assert_eq!(drawn(&json!({"composition": compose(shape, Some(small), Some(mine), 1920.0, 1080.0)})), Some(mine));
            // One the finder made is looked for again.
            assert_eq!(drawn(&json!({"composition": compose(shape, Some(small), None, 1920.0, 1080.0)})), None);
        }
        assert_eq!(drawn(&json!({})), None);
    }

    #[test]
    fn a_kept_box_is_only_for_the_streamer_it_was_drawn_for() {
        let a = |x: f64| json!({"x": x, "y": 0.1, "w": 0.2, "h": 0.2});
        let cams = json!({"": a(0.1), "channel": a(0.2), "big-bob": a(0.3), "anna": a(0.4), "ゆき": a(0.5)});
        let x = |who: &str| kept_for(&cams, who).map(|a| a.x);
        assert_eq!((x("anna"), x("ゆき"), x("big bob")), (Some(0.4), Some(0.5), Some(0.3)));
        assert_eq!((x(""), x("そら"), x("!!!"), x("ben")), (None, None, None, None));
    }

    #[tokio::test]
    async fn a_search_that_failed_is_not_remembered() {
        let gone = Path::new("no-such-video-for-the-face-finder.mp4");
        assert!(look(gone, 1.0, 9.0).await.is_err());
        assert_eq!(look_once(gone, 1.0, 9.0).await, None);
        assert!(!SEEN.lock().unwrap_or_else(|p| p.into_inner()).keys().any(|k| k.0 == gone.to_string_lossy()));
    }
}
