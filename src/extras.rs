//! Small touches on top of a clip: a zoom on the big moment, a progress bar, the streamer's name.

use crate::captions::{CaptionStyle, Segment};
use crate::{db, facecam, vault, wall};
use axum::extract::{Path as AxPath, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Extras {
    /// Punch in on the loudest moments.
    pub zoom: bool,
    /// A thin bar along the top that fills up as the clip plays.
    pub bar: bool,
    /// Shown small on the clip, like `@someone`.
    pub name: String,
}

impl Extras {
    pub fn of(v: &Value) -> Self {
        let mut e: Extras = serde_json::from_value(v.clone()).unwrap_or_default();
        e.name = tidy_name(&e.name);
        e
    }

    /// What a new clip of this stream starts with, from its channel's profile. The zoom and the bar
    /// are for everybody, a name only for the streamer it was typed for. The single name older
    /// versions kept could be anybody's, so it's not used.
    pub fn for_new_clip(profile: &Value, stream: Option<&db::VodRecord>) -> Self {
        let saved = &profile["extras"];
        let who = stream.map(facecam::streamer).unwrap_or_default();
        Extras { name: tidy_name(saved["names"][&who].as_str().unwrap_or("")), ..Extras::of(saved) }
    }
}

fn tidy_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).take(40).collect()
}

const STEP: f64 = 0.1;
const RATE: usize = 8000;

/// Loud peaks in the audio, as seconds from its start: well above how loud it usually is, and
/// far enough apart that every zoom means something.
pub fn peaks(levels: &[f64]) -> Vec<f64> {
    let mut sorted: Vec<f64> = levels.iter().copied().filter(|v| *v > 1.0).collect();
    if sorted.len() < 20 {
        return Vec::new();
    }
    sorted.sort_by(f64::total_cmp);
    let usual = sorted[sorted.len() / 2];
    // Three steps at a time, so a single click or pop doesn't count.
    let smooth: Vec<f64> = (0..levels.len()).map(|i| { let w = &levels[i..(i + 3).min(levels.len())]; w.iter().sum::<f64>() / w.len() as f64 }).collect();
    let mut order: Vec<usize> = (0..smooth.len()).filter(|&i| smooth[i] > usual * 1.8).collect();
    order.sort_by(|a, b| smooth[*b].total_cmp(&smooth[*a]));
    let most = ((levels.len() as f64 * STEP / 9.0).ceil() as usize).clamp(1, 5);
    let mut out: Vec<f64> = Vec::new();
    for i in order {
        // Zoom as it gets loud, not once it's over.
        let from = (0..=i).rev().take(6).take_while(|&k| smooth[k] > usual * 1.5).last().unwrap_or(i);
        let t = from as f64 * STEP;
        if out.iter().all(|o| (o - t).abs() >= 4.0) {
            out.push(t);
        }
        if out.len() == most {
            break;
        }
    }
    out.sort_by(f64::total_cmp);
    out
}

/// Where to zoom, on the finished clip's clock.
pub async fn big_moments(src: &Path, segments: &[Segment]) -> Vec<f64> {
    let lo = segments.iter().map(|s| s.src_start).fold(f64::MAX, f64::min);
    let hi = segments.iter().map(|s| s.src_end).fold(0.0, f64::max);
    if hi <= lo || hi - lo > 900.0 {
        return Vec::new();
    }
    let out = crate::util::tokio_cmd("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{lo:.3}"), "-t", &format!("{:.3}", hi - lo), "-i"])
        .arg(src)
        // A gap in the sound becomes silence, or every zoom after it would come early.
        .args(["-vn", "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-ar", &RATE.to_string(), "-f", "s16le", "-"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await;
    let Ok(out) = out else { return Vec::new() };
    let window = (RATE as f64 * STEP) as usize * 2;
    let levels: Vec<f64> = out.stdout.chunks(window).map(|c| { let (s, n) = c.as_chunks::<2>().0.iter().fold((0.0, 0), |(s, n), b| { let v = i16::from_le_bytes(*b) as f64; (s + v * v, n + 1) }); (s / f64::from(n.max(1))).sqrt() }).collect();
    let end: f64 = segments.iter().map(|s| s.out_len()).sum();
    on_the_clip(&peaks(&levels), lo, segments).into_iter().filter(|t| *t > 0.4 && *t < end - 1.0).collect()
}

fn on_the_clip(times: &[f64], lo: f64, segments: &[Segment]) -> Vec<f64> {
    let mut out = Vec::new();
    let mut offset = 0.0;
    for s in segments {
        out.extend(times.iter().map(|t| t + lo).filter(|t| *t >= s.src_start && *t < s.src_end).map(|t| offset + (t - s.src_start) / s.speed.max(0.01)));
        offset += s.out_len();
    }
    out
}

/// Fast in, short hold, slow out. Goes before the captions, so those stay still.
pub fn zoom_filter(at: &[f64]) -> String {
    if at.is_empty() {
        return String::new();
    }
    let hits: Vec<String> = at.iter().map(|t| format!("max(0,min((time-{t:.2})/0.12,({:.2}-time)/0.45))", t + 1.7)).collect();
    format!("zoompan=z='1+0.14*min(1,{})':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':d=1:s=1080x1920:fps=60", hits.join("+"))
}

/// A bar that fills from the left. `from` and `to` are filter labels.
pub fn bar_filters(from: &str, to: &str, total: f64, style: &CaptionStyle) -> Vec<String> {
    let c = style.highlight_color.trim_start_matches('#');
    let c = if c.len() == 6 && c.chars().all(|x| x.is_ascii_hexdigit()) { c } else { "FF5B38" };
    vec![format!("color=c=0x{c}:s=1080x14:r=60:d={total:.3}[xbar]"), format!("[{from}][xbar]overlay=x='-W+W*t/{total:.3}':y=0:eof_action=pass[{to}]")]
}

/// Add the name to finished captions. On a split clip it sits on the seam.
pub fn with_name(ass: &str, name: &str, comp: &Value, total: f64, style: &CaptionStyle) -> String {
    let y = if comp["mode"] == "split_facecam" { (1920.0 * comp["split_ratio_top"].as_f64().unwrap_or(0.44).clamp(0.2, 0.8)).round() } else { 215.0 };
    let look = format!("Name,{},46,&H00FFFFFF,&H00FFFFFF,&H50101010,&H50101010,-1,0,0,0,100,100,1,0,3,14,0,5,40,40,40,-1", style.font.replace(',', " "));
    let clean: String = name.chars().map(|c| match c { '{' => '(', '}' => ')', '\\' => '/', c => c }).collect();
    let clock = |t: f64| format!("{}:{:02}:{:05.2}", (t / 3600.0) as u32, ((t % 3600.0) / 60.0) as u32, t % 60.0);
    let out = crate::captions::add_style(ass, &look);
    format!("{out}Dialogue: 4,{},{},Name,,0,0,0,,{{\\an5\\pos(540,{y})}}{clean}\n", clock(0.0), clock(total))
}

// ------------------------------------------------------------------ settings

fn fail(code: StatusCode, m: impl Into<String>) -> Response {
    (code, Json(json!({"ok": false, "error": m.into()}))).into_response()
}

#[derive(Deserialize)]
struct Who {
    #[serde(default)]
    channel: String,
    /// The stream a clip would come from.
    #[serde(default)]
    vod: String,
}

/// What new clips get. Without a stream, the name is only there when just one streamer has one.
async fn api_get(Query(q): Query<Who>) -> Response {
    let profile = vault::load_channel_profile(&vault::slugify(&q.channel));
    let mut e = Extras::for_new_clip(&profile, db::get_vod(&q.vod).as_ref());
    if q.vod.is_empty() && let Some(names) = profile["extras"]["names"].as_object().filter(|n| n.len() == 1) {
        e.name = names.values().filter_map(Value::as_str).map(tidy_name).collect();
    }
    Json(json!(e)).into_response()
}

#[derive(Deserialize)]
struct Set {
    #[serde(flatten)]
    extras: Value,
    #[serde(default)]
    always: bool,
}

/// Start a channel's new clips with these. False when there's a name and nobody knows whose it is.
fn keep(clip: &db::ClipRecord, new: &Extras) -> Result<bool, String> {
    let stream = clip.plan["source_vod"]["vod_id"].as_str().and_then(db::get_vod);
    let who = stream.as_ref().map(facecam::streamer).unwrap_or_default();
    let mut p = vault::load_channel_profile(&clip.channel_slug);
    let mut names = p["extras"]["names"].as_object().cloned().unwrap_or_default();
    if new.name.is_empty() {
        names.remove(&who);
    } else if !who.is_empty() {
        names.insert(who.clone(), json!(new.name));
    }
    p["extras"] = json!({"zoom": new.zoom, "bar": new.bar, "names": names});
    vault::save_channel_profile(&clip.channel_slug, &p)?;
    Ok(new.name.is_empty() || !who.is_empty())
}

async fn api_set(AxPath(id): AxPath<String>, Json(b): Json<Set>) -> Response {
    let clip = match wall::to_render(&id) {
        Ok(c) => c,
        Err((code, m)) => return fail(code, m),
    };
    let new = Extras::of(&b.extras);
    let mut note = None;
    if b.always {
        match keep(&clip, &new) {
            Ok(true) => {}
            Ok(false) => note = Some("I don't know whose stream this is, so the name is only for this clip."),
            Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        }
    }
    if Extras::of(&clip.plan["extras"]) == new {
        return if b.always { Json(json!({"ok": true, "job_id": null, "note": note})).into_response() } else { fail(StatusCode::BAD_REQUEST, "Nothing is changed yet.") };
    }
    match wall::change(&clip, json!({"extras": new, "note": "extras"})).await {
        Ok(j) => Json(json!({"ok": true, "job_id": j, "note": note})).into_response(),
        Err((code, m)) => fail(code, m),
    }
}

pub fn routes() -> Router {
    Router::new().route("/api/wall/extras", get(api_get)).route("/api/clips/{id}/extras", post(api_set))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zooms_on_the_loud_parts_only() {
        let mut l = vec![500.0; 300];
        l[100..108].fill(4000.0);
        l[115..118].fill(3500.0);
        l[220..226].fill(2500.0);
        l[50] = 9000.0 / 3.0; // one pop, gone in a tenth of a second
        let p = peaks(&l);
        assert!(p.iter().any(|t| (t - 10.0).abs() < 0.4) && p.iter().any(|t| (t - 22.0).abs() < 0.4), "{p:?}");
        assert!(p.windows(2).all(|w| w[1] - w[0] >= 4.0) && p.len() <= 4);
        assert!(peaks(&[500.0; 300]).is_empty(), "nothing stands out, nothing zooms");
        assert!(peaks(&[0.0; 300]).is_empty());
        assert_eq!(zoom_filter(&[]), "");
    }

    #[test]
    fn moments_follow_the_cuts() {
        let s = |a, b, speed| Segment { src_start: a, src_end: b, speed };
        // 100..104 kept, 104..106 cut out, 106..110 at double speed.
        let got = on_the_clip(&[2.0, 5.0, 8.0], 100.0, &[s(100.0, 104.0, 1.0), s(106.0, 110.0, 2.0)]);
        assert_eq!(got, vec![2.0, 5.0]);
    }

    #[test]
    fn names_are_cleaned_and_placed() {
        let e = Extras::of(&json!({"zoom": true, "name": "  @some\u{7} one  "}));
        assert_eq!(e.name, "@some one");
        assert_eq!(Extras::of(&Value::Null), Extras::default());
        let st = CaptionStyle::default();
        let base = crate::captions::build_ass(&[], &st);
        let a = with_name(&base, "@x{\\b1}", &json!({"mode": "split_facecam", "split_ratio_top": 0.4}), 12.5, &st);
        assert!(a.contains("\\pos(540,768)}@x(/b1)") && a.contains("0:00:12.50") && a.contains("Style: Name,"));
        assert!(a.lines().any(|l| l.starts_with("Style: Name,") && l.ends_with(",40,40,40,-1")), "every alphabet, like the captions");
        assert_eq!(a.matches("[Events]").count(), 1);
    }
}
