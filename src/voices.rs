//! Voices: one door to every text-to-speech service CutLoop can use, free or paid.
//!
//! * `system`      the Microsoft voices built into Windows. Free, offline, no account.
//! * `fish`        Fish Audio. A free test model, and a paid one.
//! * `azure`       Microsoft's natural voices through Azure. Free monthly allowance.
//! * `elevenlabs`  ElevenLabs. Bring your own account.
//! * anything else is treated as a local OpenAI-style server (Kokoro, Piper, ...).
//!
//! Only official, documented endpoints are used, always with the user's own key.

use crate::config::{Settings, load_settings, save_env_updates};
use crate::{production, wall};
use axum::extract::Path as AxPath;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use reqwest::{RequestBuilder, Response as HttpResponse};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// Fish bills any model name it doesn't recognise as the paid one, so these are never typed by hand.
const FISH_FREE: &str = "s3-pro-free";
const FISH_PAID: &str = "s3-pro";
/// Longest thing one voice line may say.
pub const MAX_CHARS: usize = 600;

const PROVIDERS: &[(&str, &str, &str)] = &[
    ("system", "Microsoft voices on this PC", "Free. No account, works offline. Sounds a bit robotic."),
    ("fish", "Fish Audio", "Free test model with a free key. Fish only promises commercial use on the paid model."),
    ("azure", "Microsoft Azure voices", "Natural voices. Free up to 500,000 characters a month with an Azure account."),
    ("elevenlabs", "ElevenLabs", "Uses your ElevenLabs credits. Their free plan doesn't allow videos that earn money."),
    ("kokoro", "Local voice server", "Free and private, if you run Kokoro or Piper on this PC."),
];

fn known(provider: &str) -> bool {
    PROVIDERS.iter().any(|p| p.0 == provider)
}

fn connected(s: &Settings, provider: &str) -> bool {
    match provider {
        "system" => cfg!(windows),
        "fish" => !s.fish_api_key.is_empty(),
        "azure" => !s.azure_speech_key.is_empty() && !s.azure_speech_region.is_empty(),
        "elevenlabs" => !s.elevenlabs_api_key.is_empty(),
        _ => !s.tts_base_url.is_empty(),
    }
}

fn saved_voice<'a>(s: &'a Settings, provider: &str) -> &'a str {
    match provider {
        "system" => &s.system_voice,
        "fish" => &s.fish_voice_id,
        "azure" => &s.azure_speech_voice,
        "elevenlabs" => &s.elevenlabs_voice_id,
        _ => &s.tts_voice,
    }
}

fn valid_voice(v: &str) -> bool {
    v.len() <= 120 && v.chars().all(|c| c.is_alphanumeric() || " -_.:()".contains(c))
}

fn valid_region(r: &str) -> bool {
    !r.is_empty() && r.len() <= 40 && r.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn azure_url(s: &Settings, path: &str) -> Result<String, String> {
    if !s.azure_speech_base_url.is_empty() {
        return Ok(format!("{}/{path}", s.azure_speech_base_url.trim_end_matches('/')));
    }
    if !valid_region(&s.azure_speech_region) {
        return Err("Azure needs a region, like eastus.".into());
    }
    Ok(format!("https://{}.tts.speech.microsoft.com/cognitiveservices/{path}", s.azure_speech_region))
}

fn client(secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder().timeout(Duration::from_secs(secs)).build().map_err(|e| e.to_string())
}

async fn call(name: &str, req: RequestBuilder) -> Result<HttpResponse, String> {
    // `without_url` keeps addresses (and anything in them) out of messages.
    let r = req.send().await.map_err(|e| format!("Couldn't reach {name}: {}", e.without_url()))?;
    match r.status().as_u16() {
        200..=299 => Ok(r),
        401 | 403 => Err(format!("{name} didn't accept that key. Check it and save it again.")),
        402 => Err(format!("{name} says this account is out of credit.")),
        404 => Err(format!("{name} doesn't have that voice any more. Pick another.")),
        429 => Err(format!("{name} says you've hit its limit for now. Wait a bit, or use another voice.")),
        c => Err(format!("{name} had a problem (error {c}). Try again in a minute.")),
    }
}

fn xml(t: &str) -> String {
    t.chars().filter(|c| !c.is_control() || c.is_whitespace()).collect::<String>().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// `en-US-AvaNeural` → `en-US`.
fn locale_of(voice: &str) -> String {
    let l: Vec<&str> = voice.splitn(3, '-').take(2).collect();
    if l.len() == 2 { l.join("-") } else { "en-US".into() }
}

fn ssml(voice: &str, text: &str) -> String {
    format!("<speak version='1.0' xml:lang='{}'><voice name='{}'>{}</voice></speak>", xml(&locale_of(voice)), xml(voice), xml(text))
}

/// Windows' own speech engine. Everything the user typed travels in files and environment
/// variables, never in the command itself.
async fn windows_speech(script: &str, env: &[(&str, &str)]) -> Result<Vec<u8>, String> {
    if !cfg!(windows) {
        return Err("The built-in Microsoft voices only exist on Windows.".into());
    }
    let mut c = crate::util::tokio_cmd("powershell");
    c.args(["-NoProfile", "-NonInteractive", "-Command", script]).kill_on_drop(true);
    for (k, v) in env {
        c.env(k, v);
    }
    let out = tokio::time::timeout(Duration::from_secs(60), c.output()).await.map_err(|_| "Windows took too long to speak.".to_string())?.map_err(|e| format!("Couldn't start the Windows voice: {e}"))?;
    if out.status.success() { Ok(out.stdout) } else { Err("The Windows voice didn't work. Pick another voice and try again.".into()) }
}

async fn speak_system(voice: &str, text: &str) -> Result<Vec<u8>, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let (txt, wav) = (dir.path().join("say.txt"), dir.path().join("say.wav"));
    std::fs::write(&txt, text).map_err(|e| e.to_string())?;
    let script = "$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Speech; $s=New-Object System.Speech.Synthesis.SpeechSynthesizer; \
        if($env:CL_VOICE){$s.SelectVoice($env:CL_VOICE)}; $s.SetOutputToWaveFile($env:CL_WAV); \
        $s.Speak([IO.File]::ReadAllText($env:CL_TXT,[Text.Encoding]::UTF8)); $s.Dispose()";
    windows_speech(script, &[("CL_VOICE", voice), ("CL_WAV", &wav.to_string_lossy()), ("CL_TXT", &txt.to_string_lossy())]).await?;
    std::fs::read(&wav).map_err(|_| "The Windows voice made no sound.".to_string())
}

/// Turn text into audio bytes (mp3 or wav) with one service.
pub async fn speak(s: &Settings, provider: &str, voice: &str, text: &str) -> Result<Vec<u8>, String> {
    let voice = if voice.is_empty() { saved_voice(s, provider) } else { voice };
    if !valid_voice(voice) {
        return Err("That voice name isn't valid.".into());
    }
    if provider != "kokoro" && known(provider) && !connected(s, provider) {
        let name = PROVIDERS.iter().find(|p| p.0 == provider).map_or(provider, |p| p.1);
        return Err(if provider == "system" { "The built-in Microsoft voices only exist on Windows.".into() } else { format!("Connect {name} first by saving your key.") });
    }
    let c = client(90)?;
    let resp = match provider {
        "system" => return speak_system(voice, text).await,
        "fish" => {
            let mut body = json!({"text": text, "format": "mp3"});
            if !voice.is_empty() {
                body["reference_id"] = json!(voice);
            }
            let model = if s.fish_paid { FISH_PAID } else { FISH_FREE };
            call("Fish Audio", c.post(format!("{}/v1/tts", s.fish_base_url.trim_end_matches('/'))).bearer_auth(&s.fish_api_key).header("model", model).json(&body)).await?
        }
        "azure" => {
            let v = if voice.is_empty() { "en-US-AvaMultilingualNeural" } else { voice };
            let req = c
                .post(azure_url(s, "v1")?)
                .header("Ocp-Apim-Subscription-Key", &s.azure_speech_key)
                .header("X-Microsoft-OutputFormat", "audio-24khz-96kbitrate-mono-mp3")
                .header("Content-Type", "application/ssml+xml")
                .header("User-Agent", "CutLoop")
                .body(ssml(v, text));
            call("Azure", req).await?
        }
        "elevenlabs" => {
            if voice.is_empty() {
                return Err("Pick an ElevenLabs voice first.".into());
            }
            let url = format!("{}/v1/text-to-speech/{voice}?output_format=mp3_44100_128", s.elevenlabs_base_url.trim_end_matches('/'));
            call("ElevenLabs", c.post(url).header("xi-api-key", &s.elevenlabs_api_key).json(&json!({"text": text}))).await?
        }
        _ => {
            let mut req = c.post(format!("{}/audio/speech", s.tts_base_url.trim_end_matches('/'))).json(&json!({"model": provider, "voice": voice, "input": text, "response_format": "mp3"}));
            if !s.tts_api_key.is_empty() {
                req = req.bearer_auth(&s.tts_api_key);
            }
            call("your local voice server", req).await?
        }
    };
    let b = resp.bytes().await.map_err(|e| e.without_url().to_string())?;
    if b.len() < 200 { Err("The voice service sent back an empty recording. Try again.".into()) } else { Ok(b.to_vec()) }
}

/// Voices a service offers: `[{id, name, detail}]`.
async fn list(s: &Settings, provider: &str) -> Result<Vec<Value>, String> {
    if provider != "kokoro" && !connected(s, provider) {
        return Ok(vec![]);
    }
    let c = client(20)?;
    let read = |r: HttpResponse| async move { r.json::<Value>().await.map_err(|_| "Got an answer I couldn't read. Try again.".to_string()) };
    let txt = |v: &Value| v.as_str().unwrap_or("").to_string();
    Ok(match provider {
        "system" => {
            let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Add-Type -AssemblyName System.Speech; \
                (New-Object System.Speech.Synthesis.SpeechSynthesizer).GetInstalledVoices() | Where-Object {$_.Enabled} | ForEach-Object { $_.VoiceInfo.Name + '|' + $_.VoiceInfo.Culture.Name }";
            let out = String::from_utf8_lossy(&windows_speech(script, &[]).await?).to_string();
            out.lines().filter_map(|l| l.trim().split_once('|')).map(|(n, l)| json!({"id": n, "name": n.replace(" Desktop", ""), "detail": l})).collect()
        }
        "fish" => {
            // Only voices that are licensed or made up: public clones of real people stay out of the list.
            let url = format!("{}/model?source=licensed&source=voice_design&language=en&sort_by=score&page_size=50", s.fish_base_url.trim_end_matches('/'));
            let v = read(call("Fish Audio", c.get(url).bearer_auth(&s.fish_api_key)).await?).await?;
            v["items"].as_array().into_iter().flatten().map(|m| json!({"id": m["_id"], "name": m["title"], "detail": m["languages"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).collect::<Vec<_>>().join(", ")})).collect()
        }
        "azure" => {
            let v = read(call("Azure", c.get(azure_url(s, "voices/list")?).header("Ocp-Apim-Subscription-Key", &s.azure_speech_key)).await?).await?;
            let mut out: Vec<Value> = v.as_array().into_iter().flatten().map(|m| json!({"id": m["ShortName"], "name": m["DisplayName"], "detail": format!("{}, {}", txt(&m["LocaleName"]), txt(&m["Gender"]).to_lowercase())})).collect();
            // English first, then everything else in Microsoft's order.
            out.sort_by_key(|m| !txt(&m["id"]).starts_with("en-US"));
            out
        }
        "elevenlabs" => {
            let url = format!("{}/v2/voices?page_size=100", s.elevenlabs_base_url.trim_end_matches('/'));
            let v = read(call("ElevenLabs", c.get(url).header("xi-api-key", &s.elevenlabs_api_key)).await?).await?;
            v["voices"].as_array().into_iter().flatten().map(|m| json!({"id": m["voice_id"], "name": m["name"], "detail": m["category"]})).collect()
        }
        _ => {
            let v = read(call("your local voice server", c.get(format!("{}/audio/voices", s.tts_base_url.trim_end_matches('/')))).await?).await?;
            v["voices"].as_array().into_iter().flatten().filter_map(|m| m.as_str().or(m["id"].as_str()).map(|id| json!({"id": id, "name": id, "detail": ""}))).collect()
        }
    })
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

fn fail(msg: impl Into<String>) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": msg.into()}))).into_response()
}

fn state() -> Value {
    let s = load_settings();
    // Out of the box nothing needs setting up: Windows' own voices are the starting point.
    let chosen = [&s.voice_pick, &s.tts_provider].into_iter().find(|p| known(p) && (*p == &s.voice_pick || *p != "kokoro")).cloned().unwrap_or_else(|| if cfg!(windows) { "system" } else { "kokoro" }.into());
    let list: Vec<Value> = PROVIDERS
        .iter()
        .filter(|p| p.0 != "system" || cfg!(windows))
        .map(|(id, name, about)| json!({"id": id, "name": name, "about": about, "ready": connected(&s, id), "needs_key": matches!(*id, "fish" | "azure" | "elevenlabs"), "voice": saved_voice(&s, id)}))
        .collect();
    json!({"provider": chosen, "providers": list, "fish_paid": s.fish_paid, "azure_region": s.azure_speech_region, "max_chars": MAX_CHARS})
}

async fn api_state() -> Response {
    Json(state()).into_response()
}

async fn api_list(AxPath(provider): AxPath<String>) -> Response {
    if !known(&provider) {
        return fail("I don't know that voice service.");
    }
    match list(&load_settings(), &provider).await {
        Ok(v) => Json(json!({"voices": v})).into_response(),
        Err(e) => fail(e),
    }
}

#[derive(Deserialize)]
struct SaveReq {
    provider: String,
    #[serde(default)]
    voice: Option<String>,
    /// Empty string disconnects the service.
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    paid: Option<bool>,
}

async fn api_save(Json(b): Json<SaveReq>) -> Response {
    if !known(&b.provider) {
        return fail("I don't know that voice service.");
    }
    let (key_name, voice_name) = match b.provider.as_str() {
        "system" => ("", "SYSTEM_VOICE"),
        "fish" => ("FISH_API_KEY", "FISH_VOICE_ID"),
        "azure" => ("AZURE_SPEECH_KEY", "AZURE_SPEECH_VOICE"),
        "elevenlabs" => ("ELEVENLABS_API_KEY", "ELEVENLABS_VOICE_ID"),
        _ => ("", "TTS_VOICE"),
    };
    let mut up = HashMap::from([("TTS_PROVIDER".to_string(), b.provider.clone()), ("VOICE_PICK".to_string(), b.provider.clone())]);
    if let Some(v) = b.voice.map(|v| v.trim().to_string()) {
        if !valid_voice(&v) {
            return fail("That voice name isn't valid.");
        }
        up.insert(voice_name.into(), v);
    }
    if let Some(k) = b.key.map(|k| k.trim().to_string()).filter(|_| !key_name.is_empty()) {
        if k.len() > 400 || !k.chars().all(|c| c.is_ascii_graphic() && !"\"'#\\".contains(c)) {
            return fail("That doesn't look like a key. Copy it again, with no spaces.");
        }
        up.insert(key_name.into(), k);
    }
    if let Some(r) = b.region.map(|r| r.trim().to_lowercase().replace(' ', "")) {
        if !valid_region(&r) {
            return fail("The region should look like eastus.");
        }
        up.insert("AZURE_SPEECH_REGION".into(), r);
    }
    if let Some(p) = b.paid {
        up.insert("FISH_PAID".into(), p.to_string());
    }
    match save_env_updates(&up) {
        Ok(()) => Json(state()).into_response(),
        Err(e) => fail(e),
    }
}

#[derive(Deserialize)]
struct SayReq {
    #[serde(default)]
    clip_id: String,
    provider: String,
    #[serde(default)]
    voice: String,
    #[serde(default)]
    text: String,
    /// Seconds into the clip.
    #[serde(default)]
    at: f64,
}

fn check_text(t: &str) -> Result<String, String> {
    let t = t.trim();
    match t.chars().count() {
        0 => Err("Type what the voice should say.".into()),
        n if n > MAX_CHARS => Err(format!("That's {n} characters. Keep it under {MAX_CHARS}.")),
        _ => Ok(t.to_string()),
    }
}

async fn api_preview(Json(b): Json<SayReq>) -> Response {
    let text = match check_text(&b.text) {
        Ok(t) => t,
        Err(e) => return fail(e),
    };
    match speak(&load_settings(), &b.provider, b.voice.trim(), &text).await {
        Ok(a) => ([(header::CONTENT_TYPE, if a.starts_with(b"RIFF") { "audio/wav" } else { "audio/mpeg" }), (header::CACHE_CONTROL, "no-store")], a).into_response(),
        Err(e) => fail(e),
    }
}

/// Put a voice line on a finished clip, or take it off again when `text` is empty.
async fn api_put(Json(b): Json<SayReq>) -> Response {
    let clip = match wall::to_change(&b.clip_id) {
        Ok(c) => c,
        Err((code, m)) => return wall::fail(code, m),
    };
    if clip.pipeline != "vod_clip" {
        return fail("Voices can only be added to clips made from a stream.");
    }
    if !Path::new(&clip.source_path).is_file() {
        return fail("The stream's video file was deleted, so this clip can't be changed.");
    }
    let (line, note) = if b.text.trim().is_empty() {
        if !clip.plan["voice_line"].is_object() {
            return fail("There's no voice on this clip.");
        }
        (Value::Null, "voice removed".to_string())
    } else {
        let text = match check_text(&b.text) {
            Ok(t) => t,
            Err(e) => return fail(e),
        };
        let len = clip.probes["video"]["duration_sec"].as_f64().unwrap_or(0.0);
        if !b.at.is_finite() || b.at < 0.0 || (len > 0.0 && b.at > len - 0.5) {
            return fail("The voice has to start inside the clip.");
        }
        let out = crate::config::exports_dir().join(&clip.channel_slug).join("voices").join(format!("{}_{}.wav", clip.id, &uuid::Uuid::new_v4().simple().to_string()[..8]));
        if let Err(e) = production::synthesize_with(&b.provider, b.voice.trim(), &text, &out).await {
            return fail(e);
        }
        let o = out.clone();
        let dur = tokio::task::spawn_blocking(move || crate::probes::media_duration(&o)).await.unwrap_or(0.0);
        if dur <= 0.0 || (len > 0.0 && b.at + dur > len + 0.25) {
            let _ = std::fs::remove_file(&out);
            return fail(if dur <= 0.0 { "The recording came back empty. Try again.".to_string() } else { format!("That takes {dur:.0} seconds to say, and only {:.0} are left in the clip. Make it shorter.", len - b.at) });
        }
        (json!({"path": out.to_string_lossy(), "text": text, "at_sec": b.at, "duration_sec": dur, "provider": b.provider, "voice": b.voice.trim()}), "voice added".to_string())
    };
    let made = line["path"].as_str().map(String::from);
    match wall::change(&clip, json!({"voice_line": line, "note": note})).await {
        Ok(j) => (StatusCode::ACCEPTED, Json(json!({"ok": true, "job_id": j}))).into_response(),
        Err((code, m)) => {
            // Speaking takes a while, so another change may have got in first.
            if let Some(f) = made {
                let _ = std::fs::remove_file(f);
            }
            wall::fail(code, m)
        }
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/wall/voices", get(api_state).post(api_save))
        .route("/api/wall/voices/preview", post(api_preview))
        .route("/api/wall/voices/{provider}", get(api_list))
        .route("/api/wall/voice", post(api_put))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_cannot_break_out_of_the_speech_markup() {
        let s = ssml("en-GB-SoniaNeural", "Tom & Jerry <break/> \"hi\"\u{7}");
        assert_eq!(s, "<speak version='1.0' xml:lang='en-GB'><voice name='en-GB-SoniaNeural'>Tom &amp; Jerry &lt;break/&gt; &quot;hi&quot;</voice></speak>");
        assert_eq!(locale_of("odd"), "en-US");
    }

    #[test]
    fn voice_names_and_regions_are_checked() {
        assert!(valid_voice("en-us-Ava:DragonHDLatestNeural") && valid_voice("Microsoft Zira Desktop") && valid_voice(""));
        assert!(!valid_voice("../../v1/user") && !valid_voice("a?b=c") && !valid_voice("x\ny"));
        assert!(valid_region("eastus2") && !valid_region("evil.com/") && !valid_region(""));
    }

    #[test]
    fn fish_model_names_are_exact() {
        assert_eq!((FISH_FREE, FISH_PAID), ("s3-pro-free", "s3-pro"));
    }
}
