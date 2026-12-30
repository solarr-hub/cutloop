//! Word-level captions: local speech-to-text (OpenAI-compatible `/audio/transcriptions` such as
//! whisper.cpp server / faster-whisper, or the whisper.cpp CLI), timeline remapping through the
//! edit's cuts, native ASS subtitle generation (pure white / karaoke / highlight styles with
//! safe-zone positioning) and synchronized profanity censoring + FFmpeg bleep/mute filters.

use crate::config::load_settings;
use regex::Regex;
use reqwest::multipart;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Transcript {
    pub text: String,
    pub language: String,
    pub engine: String,
    pub words: Vec<Word>,
}

/// One kept piece of the source in output order (after cuts, speed ramps and silence trimming).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub src_start: f64,
    pub src_end: f64,
    pub speed: f64,
}

impl Segment {
    pub fn out_len(&self) -> f64 {
        ((self.src_end - self.src_start) / self.speed.max(0.01)).max(0.0)
    }
}

// ---------------------------------------------------------------------------
// Style
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaptionStyle {
    pub enabled: bool,
    pub font: String,
    pub font_size: u32,
    pub color: String,
    pub highlight_color: String,
    pub outline_color: String,
    pub outline: f64,
    pub shadow: f64,
    /// `pure_white` (whole line) | `karaoke` (fills up) | `highlight` (one word lit) | `build` (words appear)
    #[serde(rename = "style")]
    pub mode: String,
    pub words_per_chunk: usize,
    pub safe_y_px: i64,
    pub uppercase: bool,
    pub censor: bool,
    /// `bleep` | `mute`
    pub censor_mode: String,
    /// `standard` | `strict`
    pub censor_level: String,
    pub profanity_extra: Vec<String>,
    pub profanity_allow: Vec<String>,
    /// Which look this came from, for showing it as picked.
    pub look: String,
    pub italic: bool,
    pub spacing: f64,
    /// Lean in degrees, positive leans up to the right.
    pub tilt: f64,
    /// How the words arrive: `none` | `rise` | `slam` | `bounce` | `shake`
    pub motion: String,
    /// Size of the lit word in percent.
    pub active_scale: u32,
    /// `none` | `word` (behind the lit word) | `line` (behind everything)
    pub boxed: String,
    pub box_color: String,
    /// Glow size in pixels, 0 = off.
    pub glow: f64,
    pub glow_color: String,
    /// Red and cyan ghost images this many pixels apart, 0 = off.
    pub split: f64,
    /// Lit-word colours used in turn, one per caption. Empty = `highlight_color`.
    pub palette: Vec<String>,
    /// Always colour the strongest word of a caption.
    pub keywords: bool,
    /// What the words are in ("es"), which decides what counts as swearing. Empty means English.
    #[serde(skip)]
    pub language: String,
}

impl Default for CaptionStyle {
    fn default() -> Self {
        CaptionStyle {
            enabled: false,
            font: "Arial Black".into(),
            font_size: 92,
            color: "#FFFFFF".into(),
            highlight_color: "#FFE600".into(),
            outline_color: "#000000".into(),
            outline: 6.0,
            shadow: 2.0,
            mode: "highlight".into(),
            words_per_chunk: 3,
            safe_y_px: 1320,
            uppercase: true,
            censor: true,
            censor_mode: "bleep".into(),
            censor_level: "standard".into(),
            profanity_extra: Vec::new(),
            profanity_allow: Vec::new(),
            look: String::new(),
            italic: false,
            spacing: 0.0,
            tilt: 0.0,
            motion: "none".into(),
            active_scale: 112,
            boxed: "none".into(),
            box_color: "#7A3CFF".into(),
            glow: 0.0,
            glow_color: "#00E0FF".into(),
            split: 0.0,
            palette: Vec::new(),
            keywords: false,
            language: String::new(),
        }
    }
}

/// Everything a look decides. Swearing, on/off and the rest stay as the channel has them.
pub const LOOK_KEYS: &[&str] = &[
    "look", "style", "font", "font_size", "color", "highlight_color", "outline_color", "outline", "shadow", "words_per_chunk", "safe_y_px", "uppercase", "italic", "spacing", "tilt", "motion",
    "active_scale", "boxed", "box_color", "glow", "glow_color", "split", "palette", "keywords",
];

fn is_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit())
}

fn str_list(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_lowercase())).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default()
}

impl CaptionStyle {
    /// Read `captions:` from a channel `PROFILE.yaml` (or an edit plan's `captions` object).
    pub fn from_value(c: &Value) -> Self {
        let d = CaptionStyle::default();
        let s = |k: &str, def: &str| c[k].as_str().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).unwrap_or_else(|| def.to_string());
        let mode = s("style", &d.mode).to_lowercase();
        let mode = match mode.as_str() {
            "white" | "pure_white" | "plain" => "pure_white".to_string(),
            "karaoke" => "karaoke".to_string(),
            "build" => "build".to_string(),
            _ => "highlight".to_string(),
        };
        let num = |k: &str, def: f64, lo: f64, hi: f64| c[k].as_f64().filter(|v| v.is_finite()).unwrap_or(def).clamp(lo, hi);
        let one_of = |k: &str, all: &[&str]| c[k].as_str().filter(|v| all.contains(v)).unwrap_or(all[0]).to_string();
        CaptionStyle {
            look: s("look", "").chars().filter(|c| c.is_alphanumeric() || *c == '-').take(60).collect(),
            italic: c["italic"].as_bool().unwrap_or(false),
            spacing: num("spacing", 0.0, -5.0, 30.0),
            tilt: num("tilt", 0.0, -15.0, 15.0),
            motion: one_of("motion", &["none", "rise", "slam", "bounce", "shake"]),
            active_scale: num("active_scale", d.active_scale as f64, 80.0, 160.0) as u32,
            boxed: one_of("boxed", &["none", "word", "line"]),
            box_color: s("box_color", &d.box_color),
            glow: num("glow", 0.0, 0.0, 40.0),
            glow_color: s("glow_color", &d.glow_color),
            split: num("split", 0.0, 0.0, 20.0),
            palette: c["palette"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|v| is_color(v)).take(8).map(String::from).collect(),
            keywords: c["keywords"].as_bool().unwrap_or(false),
            language: String::new(),
            enabled: c["enabled"].as_bool().unwrap_or(d.enabled),
            font: s("font", &d.font).chars().filter(|c| !c.is_control() && !matches!(c, ',' | '{' | '}' | '\\')).take(80).collect(),
            font_size: c["font_size"].as_u64().map(|v| v.clamp(24, 220) as u32).unwrap_or(d.font_size),
            color: s("color", &d.color),
            highlight_color: s("highlight_color", &d.highlight_color),
            outline_color: s("outline_color", &d.outline_color),
            outline: c["outline"].as_f64().unwrap_or(d.outline).clamp(0.0, 20.0),
            shadow: c["shadow"].as_f64().unwrap_or(d.shadow).clamp(0.0, 20.0),
            mode,
            words_per_chunk: c["words_per_chunk"].as_u64().map(|v| v.clamp(1, 6) as usize).unwrap_or(d.words_per_chunk),
            safe_y_px: c["safe_y_px"].as_i64().unwrap_or(d.safe_y_px).clamp(160, 1760),
            uppercase: c["uppercase"].as_bool().unwrap_or(d.uppercase),
            censor: c["censor"].as_bool().unwrap_or(d.censor),
            censor_mode: if s("censor_mode", &d.censor_mode).eq_ignore_ascii_case("mute") { "mute".into() } else { "bleep".into() },
            censor_level: if s("censor_level", &d.censor_level).eq_ignore_ascii_case("strict") { "strict".into() } else { "standard".into() },
            profanity_extra: str_list(&c["profanity_extra"]),
            profanity_allow: str_list(&c["profanity_allow"]),
        }
    }
}

/// `#RRGGBB` → ASS `&H00BBGGRR` (alpha 00 = opaque).
pub fn ass_color(hex: &str) -> String {
    let h = hex.trim().trim_start_matches('#');
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return "&H00FFFFFF".into();
    }
    format!("&H00{}{}{}", &h[4..6], &h[2..4], &h[0..2]).to_uppercase()
}

/// Seconds → ASS `H:MM:SS.cc`.
pub fn ass_time(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    format!("{}:{:02}:{:02}.{:02}", cs / 360_000, (cs / 6000) % 60, (cs / 100) % 60, cs % 100)
}

/// Seconds → SRT `HH:MM:SS,mmm`.
pub fn srt_time(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000)
}

fn ass_escape(s: &str) -> String {
    s.replace('\\', "").replace('{', "(").replace('}', ")").replace('\n', " ")
}

// ---------------------------------------------------------------------------
// Profanity
// ---------------------------------------------------------------------------

static PROFANITY_STANDARD: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"^(mother|cluster|mind|butt|dumb)?f+u+c+k+(ing|in|er|ers|ed|s|up|ups|off|able|boys?|bois?|heads?|faces?|wits?|tards?)?$",
        r"^(bull|horse|dip|ape|bat|holy)?sh+i+t+(ty|s|ting|ter|ted|heads?|shows?|bags?|holes?|less)?$",
        r"^bitch(es|y|ing|ed)?$",
        r"^cunts?$",
        r"^dick(head|s|wad)?$",
        r"^cock(sucker|suckers)?$",
        r"^puss(y|ies)$",
        r"^(dumb|jack|bad|smart|kick|fat|lard)?ass(es|holes?|hats?|wipes?)?$",
        r"^bastards?$",
        r"^twats?$",
        r"^wank(er|ers|ing)?$",
        r"^pricks?$",
        r"^sluts?$",
        r"^whores?$",
        r"^goddamn(it|ed)?$",
    ]
    .iter()
    .map(|p| Regex::new(p).unwrap())
    .collect()
});

static PROFANITY_STRICT_EXTRA: LazyLock<Vec<Regex>> =
    LazyLock::new(|| [r"^damn(it|ed)?$", r"^hell$", r"^crap(py|s)?$", r"^piss(ed|ing)?$", r"^bloody$"].iter().map(|p| Regex::new(p).unwrap()).collect());

/// These mean the same wherever they're said.
static SLURS_ANYWHERE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(n+i+g{2,}(a+h?|a+s+|a+z+|e+r+s*|u+h*)|faggots?)$").unwrap());

/// Slurs an English speaker's clip can be taken down for. English only: the second one is ordinary French.
static SLURS_EN: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [r"^fag(s|gy|got|gots|gotry)?$", r"^(lib|fuck)?retard(s|ed)?$", r"^trann(y|ies)$", r"^kikes?$", r"^spics?$", r"^wetbacks?$", r"^(rag|towel)heads?$", r"^pakis?$", r"^gooks?$"]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
});

/// The common swear words of other languages, whole words only. English ones count everywhere too.
const SWEARS: &[(&str, &[&str])] = &[
    ("es", &["puta", "putas", "puto", "putos", "mierda", "mierdas", "joder", "jodido", "coño", "cabrón", "cabron", "cabrones", "pendejo", "pendeja", "pendejos", "chingar", "chingada", "chingado", "verga", "culero", "gilipollas", "hijueputa"]),
    ("pt", &["merda", "porra", "caralho", "puta", "putas", "foda", "foder", "fodido", "fodida", "fodase", "buceta", "cuzão", "arrombado"]),
    ("fr", &["merde", "merdes", "putain", "pute", "putes", "connard", "connards", "connasse", "salope", "salopes", "enculé", "enculés", "enculer", "niquer", "nique"]),
    ("de", &["scheiße", "scheisse", "scheiß", "scheiss", "ficken", "ficker", "gefickt", "fick", "arschloch", "arschlöcher", "hurensohn", "hurensöhne", "fotze", "wichser", "schlampe"]),
    ("it", &["cazzo", "cazzi", "merda", "vaffanculo", "stronzo", "stronza", "stronzi", "puttana", "puttane", "coglione", "coglioni", "minchia"]),
    ("nl", &["kut", "klootzak", "klootzakken", "godverdomme", "hoer", "hoeren"]),
    ("pl", &["kurwa", "kurwy", "kurwo", "chuj", "chuja", "jebać", "jebany", "jebana", "pierdolić", "pierdolę", "pierdolony", "spierdalaj", "skurwysyn"]),
    ("tr", &["siktir", "orospu", "amk", "amına", "piç", "yarrak"]),
    ("ru", &["блять", "блядь", "бля", "сука", "суки", "хуй", "хуйня", "пизда", "пиздец", "ебать", "ебаный"]),
];

/// Slurs of other languages. One list for everybody can't work: "negro" is simply Spanish for black.
const SLURS: &[(&str, &[&str])] = &[
    ("es", &["maricón", "maricon", "maricones", "sudaca", "sudacas"]),
    ("pt", &["viado", "viados", "traveco", "travecos"]),
    ("fr", &["pédé", "pédés", "bougnoule", "bougnoules", "négro", "négros", "youpin", "youpins"]),
    ("de", &["neger", "schwuchtel", "schwuchteln", "kanake", "kanaken"]),
    ("it", &["frocio", "froci", "negro", "negri"]),
    ("nl", &["neger", "negers", "flikker", "flikkers"]),
    ("pl", &["pedał", "pedały", "czarnuch", "czarnuchy"]),
    ("tr", &["ibne", "ibneler"]),
    ("ru", &["пидор", "пидоры", "пидорас", "пидорасы", "хач", "хачи", "нигер", "нигеры"]),
];

/// Everyday words elsewhere that look like English swearing: German for thick, ace and bright, Swedish for end.
const ORDINARY: &[(&str, &[&str])] = &[("de", &["dick", "ass", "hell"]), ("sv", &["slut"]), ("da", &["slut"]), ("no", &["slut"])];

pub fn normalize_token(word: &str) -> String {
    word.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

/// The short end of "who're" and "he'll". Glued on, those would read as "whore" and "hell".
static SHORT_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)['\u{2019}](s|re|ll|ve|d|m)\b").unwrap());

/// Everything in a word that could be swearing by itself: "big-ass" is "bigass", "big" and "ass",
/// and "l'enculé" is also "enculé".
fn parts(word: &str) -> Vec<String> {
    let word = SHORT_END.replace_all(word, "");
    let mut out = vec![normalize_token(&word)];
    out.extend(word.split(|c: char| !c.is_alphanumeric()).map(normalize_token));
    out.retain(|t| !t.is_empty());
    out
}

fn listed(lists: &[(&str, &[&str])], lang: &str, tok: &str) -> bool {
    lists.iter().any(|(l, words)| *l == lang && words.contains(&tok))
}

fn slur_token(tok: &str, lang: &str) -> bool {
    SLURS_ANYWHERE.is_match(tok) || if matches!(lang, "" | "en") { SLURS_EN.iter().any(|r| r.is_match(tok)) } else { listed(SLURS, lang, tok) }
}

/// A word that must never be a title or a post, whatever the bleep settings say. `lang` is a code, empty for English.
pub fn is_slur(word: &str, lang: &str) -> bool {
    parts(word).iter().any(|t| slur_token(t, lang))
}

/// Swearing that was already starred out by whoever wrote it down: `f***`, `sh*t`, `****`.
/// Not `5*3`, and not a note like `*laughs*`.
fn starred(word: &str) -> bool {
    word.split(|c: char| !(c.is_alphanumeric() || c == '*')).any(|p| {
        let bare = p.trim_end_matches('*');
        if bare.is_empty() { p.len() >= 3 } else { bare.starts_with(char::is_alphabetic) && (bare.contains('*') || p.len() - bare.len() >= 2) }
    })
}

pub fn is_profane(word: &str, style: &CaptionStyle) -> bool {
    let allowed = |t: &str| style.profanity_allow.iter().any(|a| a == t);
    if allowed(&normalize_token(word)) || allowed(&word.trim().to_lowercase()) {
        return false;
    }
    let lang = style.language.as_str();
    let bad = |t: &str| {
        style.profanity_extra.iter().any(|x| x == t)
            || slur_token(t, lang)
            || listed(SWEARS, lang, t)
            || (!listed(ORDINARY, lang, t) && (PROFANITY_STANDARD.iter().any(|r| r.is_match(t)) || (style.censor_level == "strict" && PROFANITY_STRICT_EXTRA.iter().any(|r| r.is_match(t)))))
    };
    starred(word) || parts(word).iter().any(|t| !allowed(t) && bad(t))
}

/// `fuck!` → `f***!` (keeps the first letter and surrounding punctuation).
pub fn mask_word(word: &str) -> String {
    let mut seen_first = false;
    word.chars()
        .map(|c| {
            seen_first &= c != '-' && !c.is_whitespace();
            if c.is_alphanumeric() {
                if seen_first {
                    '*'
                } else {
                    seen_first = true;
                    c
                }
            } else {
                c
            }
        })
        .collect()
}

/// Output-timeline intervals to bleep/mute (padded 40 ms each side, merged).
pub fn censor_intervals(words: &[Word], style: &CaptionStyle) -> Vec<(f64, f64)> {
    if !style.censor {
        return Vec::new();
    }
    let mut iv: Vec<(f64, f64)> = words
        .iter()
        .filter(|w| is_profane(&w.text, style))
        .map(|w| ((w.start - 0.04).max(0.0), w.end + 0.04))
        .collect();
    iv.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (s, e) in iv {
        if let Some(last) = merged.last_mut()
            && s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        merged.push((s, e));
    }
    merged
}

fn between_expr(intervals: &[(f64, f64)]) -> String {
    intervals.iter().map(|(s, e)| format!("between(t,{s:.3},{e:.3})")).collect::<Vec<_>>().join("+")
}

/// FFmpeg filtergraph fragments that bleep (1 kHz tone) or mute the censored intervals.
pub fn censor_filters(intervals: &[(f64, f64)], mode: &str, total_dur: f64, input: &str, output: &str) -> Vec<String> {
    if intervals.is_empty() {
        return vec![format!("[{input}]anull[{output}]")];
    }
    let expr = between_expr(intervals);
    // On or off is decided once per chunk of sound. loudnorm hands over a tenth of a second at a time and
    // the last three seconds in one go, which left swearing in or silenced the whole ending. So slice it up.
    let quiet = format!("asetnsamples=n=480:p=0,volume=volume=0:enable='{expr}'");
    if mode == "mute" {
        return vec![format!("[{input}]{quiet}[{output}]")];
    }
    // `sine` is quiet to begin with. This puts the tone a little under the voice, not lost below it.
    vec![
        format!("[{input}]{quiet}[{output}_m]"),
        format!(
            "sine=frequency=1000:sample_rate=48000:samples_per_frame=480:duration={:.3},aformat=sample_fmts=fltp:channel_layouts=stereo,volume=1.5,volume=volume=0:enable='not({expr})'[{output}_b]",
            total_dur.max(0.1)
        ),
        format!("[{output}_m][{output}_b]amix=inputs=2:duration=first:dropout_transition=0:normalize=0[{output}]"),
    ]
}

// ---------------------------------------------------------------------------
// Timeline mapping & chunking
// ---------------------------------------------------------------------------

/// Map source-timeline words onto the rendered output timeline.
/// Words mostly cut away (<35% of their duration kept) are dropped.
pub fn map_words_to_timeline(words: &[Word], segments: &[Segment]) -> Vec<Word> {
    on_timeline(words, segments, 0.35)
}

/// The same for swearing: anything of it that can still be heard counts, however little.
pub fn audible_on_timeline(words: &[Word], segments: &[Segment]) -> Vec<Word> {
    on_timeline(words, segments, 0.0)
}

/// A word before a pause is written down as lasting until the next one starts. Nobody says "shit" for
/// two seconds, so on screen it ends about when it was said. Bleeps keep the full length, to be safe.
pub fn without_tails(words: Vec<Word>) -> Vec<Word> {
    // The listener can also give a word no time at all. It was still said.
    words.into_iter().map(|w| Word { end: w.end.max(w.start + 0.1).min(w.start + 0.35 + 0.09 * w.text.chars().count() as f64), ..w }).collect()
}

fn on_timeline(words: &[Word], segments: &[Segment], least: f64) -> Vec<Word> {
    let mut out = Vec::new();
    let mut offset = 0.0;
    for seg in segments {
        let spd = seg.speed.max(0.01);
        for w in words {
            let s = w.start.max(seg.src_start);
            let e = w.end.min(seg.src_end);
            let dur = (w.end - w.start).max(0.01);
            if e <= s || (e - s) / dur < least {
                continue;
            }
            out.push(Word {
                start: offset + (s - seg.src_start) / spd,
                end: offset + (e - seg.src_start) / spd,
                text: w.text.clone(),
            });
        }
        offset += seg.out_len();
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// What ends a sentence, in every script a listener writes.
pub const SENTENCE_ENDS: &[char] = &['.', '!', '?', '\u{3002}', '\u{ff01}', '\u{ff1f}', '\u{61f}', '\u{964}'];

/// Written without spaces between words: Chinese, Japanese, Thai, Lao, Khmer and Burmese.
fn tight(c: char) -> bool {
    matches!(c, '\u{e01}'..='\u{eff}' | '\u{1000}'..='\u{109f}' | '\u{1780}'..='\u{17ff}' | '\u{3001}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff01}'..='\u{ff9f}' | '\u{20000}'..='\u{3ffff}')
}

/// A mark drawn on the letter before it, taking no room of its own.
fn rides(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{e31}' | '\u{e34}'..='\u{e3a}' | '\u{e47}'..='\u{e4e}' | '\u{eb1}' | '\u{eb4}'..='\u{ebc}' | '\u{ec8}'..='\u{ece}' | '\u{102d}'..='\u{1030}' | '\u{1032}'..='\u{103e}' | '\u{17b4}'..='\u{17d3}' | '\u{200d}' | '\u{3099}' | '\u{309a}' | '\u{fe00}'..='\u{fe0f}')
}

/// Can't start a line: vowels that follow their letter, small kana, and closing marks.
fn follows(c: char) -> bool {
    rides(c) || matches!(c, '\u{e30}' | '\u{e32}' | '\u{e33}' | '\u{e45}' | '\u{e46}' | '\u{eb0}' | '\u{eb2}' | '\u{eb3}' | '\u{102b}' | '\u{102c}' | '\u{1031}') || "、。，．・：；！？」』）】〉》〕…ー々ぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮ,.!?:;)]\"'".contains(c)
}

/// Can't end a line: vowels written before their letter, joiners, and opening marks.
fn leads(c: char) -> bool {
    matches!(c, '\u{e40}'..='\u{e44}' | '\u{ec0}'..='\u{ec4}' | '\u{1039}' | '\u{17d2}') || "「『（【〈《〔([".contains(c)
}

/// Letters in one piece of a sentence that has no spaces. Three pieces make a caption.
const PIECE_LETTERS: usize = 4;

/// Cut a word into pieces short enough to show, when it's really a sentence without spaces.
/// Any other word comes back whole.
pub fn pieces(text: &str) -> Vec<&str> {
    let size = |t: &str| t.chars().filter(|c| !rides(*c)).count();
    if !text.chars().any(tight) || size(text) <= PIECE_LETTERS {
        return vec![text];
    }
    let mut cuts = vec![0];
    let mut letters = text.char_indices().peekable();
    while let Some((_, c)) = letters.next() {
        let Some(&(at, next)) = letters.peek() else { break };
        let from = cuts[cuts.len() - 1];
        let full = size(&text[from..at]) >= PIECE_LETTERS || SENTENCE_ENDS.contains(&c) || matches!(c, '、' | '，');
        // "YouTube" in the middle of a Japanese sentence stays one word.
        if full && !follows(next) && !leads(c) && (tight(c) || tight(next)) {
            cuts.push(at);
        }
    }
    // One letter left over goes with the piece before it.
    if cuts.len() > 1 && size(&text[cuts[cuts.len() - 1]..]) < 2 {
        cuts.pop();
    }
    cuts.iter().enumerate().map(|(i, &a)| &text[a..cuts.get(i + 1).copied().unwrap_or(text.len())]).collect()
}

/// A sentence that arrived as one word, as pieces that share its time by length.
fn split_runs(words: Vec<Word>) -> Vec<Word> {
    let mut out = Vec::with_capacity(words.len());
    for w in words {
        let ps = pieces(&w.text);
        if ps.len() < 2 {
            out.push(w);
            continue;
        }
        let (all, mut at) = (w.text.chars().count() as f64, w.start);
        for p in ps {
            let end = at + (w.end - w.start) * p.chars().count() as f64 / all;
            out.push(Word { start: at, end, text: p.into() });
            at = end;
        }
    }
    out
}

/// What belongs between two words: a space, or nothing where the script has none.
fn glue(a: &str, b: &str) -> &'static str {
    if a.trim_end().ends_with(tight) || b.trim_start().starts_with(tight) { "" } else { " " }
}

/// Words as one readable line.
pub fn join_words<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for w in words.into_iter().map(str::trim).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push_str(glue(&out, w));
        }
        out.push_str(w);
    }
    out
}

/// What goes between the words of a caption with `room` letters to a line. Lines only break at
/// spaces by themselves, so text without any gets its breaks here.
fn joints(texts: &[String], room: f64) -> Vec<&'static str> {
    let width = |t: &str| t.chars().map(|c| if rides(c) { 0.0 } else if tight(c) { 1.0 } else { 0.6 }).sum::<f64>();
    let mut line = texts.first().map_or(0.0, |t| width(t));
    texts
        .windows(2)
        .map(|p| {
            let w = width(&p[1]);
            line += w;
            match glue(&p[0], &p[1]) {
                "" if line > room => {
                    line = w;
                    "\\N"
                }
                g => g,
            }
        })
        .collect()
}

fn joined(texts: &[String], joints: &[&str]) -> String {
    texts.iter().enumerate().flat_map(|(i, t)| [t.as_str(), joints.get(i).copied().unwrap_or("")]).collect()
}

/// Group words into on-screen chunks of `n` words, breaking early on pauses or sentence ends.
pub fn chunk_words(words: &[Word], n: usize, max_gap: f64) -> Vec<Vec<Word>> {
    let mut chunks: Vec<Vec<Word>> = Vec::new();
    let mut cur: Vec<Word> = Vec::new();
    for w in words {
        if w.text.trim().is_empty() {
            continue;
        }
        if let Some(prev) = cur.last() {
            let ends_sentence = prev.text.trim_end().ends_with(SENTENCE_ENDS);
            if cur.len() >= n.max(1) || w.start - prev.end > max_gap || ends_sentence {
                chunks.push(std::mem::take(&mut cur));
            }
        }
        cur.push(w.clone());
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

fn display_word(w: &Word, style: &CaptionStyle) -> String {
    let t = w.text.trim();
    let t = if style.censor && is_profane(t, style) { mask_word(t) } else { t.to_string() };
    let t = if style.uppercase { t.to_uppercase() } else { t };
    ass_escape(&t)
}

/// Words worth colouring on their own: numbers, shouting, and things people say when it goes off.
fn strength(word: &str) -> usize {
    const LOUD: &[&str] = &[
        "never", "always", "insane", "crazy", "impossible", "worst", "best", "dead", "died", "killed", "won", "lost", "win", "free", "secret", "money", "million", "thousand", "hundred", "zero", "huge", "broken",
        "banned", "holy", "clutch", "finally", "unbelievable", "nothing", "everything", "literally", "wow", "god",
    ];
    let t = normalize_token(word);
    if t.chars().any(|c| c.is_ascii_digit()) {
        return 100;
    }
    if LOUD.contains(&t.as_str()) {
        return 60;
    }
    if word.trim_end().ends_with('!') { 40 + t.len() } else { 0 }
}

/// Which layer of a caption is being written.
#[derive(Clone, Copy, PartialEq)]
enum Layer {
    Box,
    Glow,
    Ghost,
    Text,
}

/// Build a complete `.ass` subtitle file for a 1080x1920 vertical render.
pub fn build_ass(words: &[Word], style: &CaptionStyle) -> String {
    build_ass_on(words, style, 1920)
}

/// The same on a canvas 1080 wide and `height` tall.
pub fn build_ass_on(words: &[Word], style: &CaptionStyle, height: u32) -> String {
    let (primary, secondary) = if style.mode == "karaoke" {
        (ass_color(&style.highlight_color), ass_color(&style.color))
    } else {
        (ass_color(&style.color), ass_color(&style.highlight_color))
    };
    let mut out = String::new();
    out.push_str(&format!("[Script Info]\nScriptType: v4.00+\nPlayResX: 1080\nPlayResY: {height}\nWrapStyle: 0\nScaledBorderAndShadow: yes\nYCbCr Matrix: TV.709\n\n"));
    out.push_str("[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n");
    let font = style.font.replace(',', " ");
    // The last field, -1, reads the direction from the words, or Arabic comes out backwards.
    let (ital, sp, size) = (if style.italic { -1 } else { 0 }, style.spacing, style.font_size);
    out.push_str(&format!(
        "Style: Default,{font},{size},{primary},{secondary},{},&H80000000,-1,{ital},0,0,100,100,{sp:.1},0,1,{:.1},{:.1},5,70,70,0,-1\n",
        ass_color(&style.outline_color),
        style.outline,
        style.shadow
    ));
    if style.boxed != "none" {
        out.push_str(&format!("Style: Box,{font},{size},{primary},{secondary},{},&H80000000,-1,{ital},0,0,100,100,{sp:.1},0,3,{:.1},0,5,70,70,0,-1\n", ass_color(&style.box_color), (size as f64 * 0.15).max(8.0)));
    }
    out.push_str("\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");

    let mut layers = Vec::new();
    if style.boxed != "none" {
        layers.push(Layer::Box);
    }
    if style.glow > 0.0 {
        layers.push(Layer::Glow);
    }
    if style.split > 0.0 {
        layers.push(Layer::Ghost);
    }
    layers.push(Layer::Text);
    // Growing the whole line and one word at once would fight over the same setting.
    let scale = if matches!(style.motion.as_str(), "slam" | "bounce") { 100 } else { style.active_scale };

    let chunks = chunk_words(words, style.words_per_chunk, 0.65);
    for (ci, chunk) in chunks.iter().enumerate() {
        let start = chunk[0].start;
        let natural_end = chunk.last().map(|w| w.end).unwrap_or(start) + 0.20;
        let next_start = chunks.get(ci + 1).map(|c| c[0].start).unwrap_or(f64::MAX);
        let end = natural_end.min(next_start).max(start + 0.05);
        let texts: Vec<String> = chunk.iter().map(|w| display_word(w, style)).collect();
        let gaps = joints(&texts, 940.0 / (style.font_size as f64 * scale.max(100) as f64 / 100.0 + style.spacing.max(0.0)));
        let hl = ass_color(if style.palette.is_empty() { &style.highlight_color } else { &style.palette[ci % style.palette.len()] });
        let key = if style.keywords { (0..chunk.len()).max_by_key(|i| (strength(&chunk[*i].text), chunk.len() - i)).filter(|i| strength(&chunk[*i].text) > 0) } else { None };

        // Whole-line styles get one event, the others one per word.
        let frames: Vec<(f64, f64, Option<usize>)> = if matches!(style.mode.as_str(), "pure_white" | "karaoke") {
            vec![(start, end, None)]
        } else {
            (0..chunk.len())
                .map(|i| {
                    let ws = if i == 0 { start } else { chunk[i].start };
                    (ws, chunk.get(i + 1).map(|n| n.start).unwrap_or(end).min(end).max(ws + 0.02), Some(i))
                })
                .collect()
        };
        for (fi, (ws, we, active)) in frames.iter().enumerate() {
            for (li, layer) in layers.iter().enumerate() {
                let body: Vec<String> = texts
                    .iter()
                    .enumerate()
                    .map(|(j, t)| {
                        let lit = *active == Some(j);
                        let hidden = style.mode == "build" && active.is_some_and(|a| j > a);
                        let (mut on, mut off) = (String::new(), String::new());
                        if hidden {
                            on.push_str("\\alpha&HFF&");
                            // `\alpha` sets all four at once, so put back what this layer had.
                            off.push_str(match layer {
                                Layer::Box => "\\1a&HFF&\\3a&HFF&",
                                Layer::Glow => "\\1a&HFF&\\3a&H00&\\4a&HFF&",
                                _ => "\\1a&H00&\\3a&H00&\\4a&H80&",
                            });
                        } else {
                            if lit && scale != 100 {
                                on.push_str(&format!("\\fscx{scale}\\fscy{scale}"));
                                off.push_str("\\fscx100\\fscy100");
                            }
                            match layer {
                                Layer::Text if lit || (active.is_none() && key == Some(j) && style.mode != "karaoke") || (style.mode == "build" && key == Some(j)) => {
                                    on.push_str(&format!("\\c{hl}"));
                                    off.push_str(&format!("\\c{primary}"));
                                }
                                Layer::Box if style.boxed == "line" || lit => {
                                    on.push_str("\\3a&H00&");
                                    off.push_str("\\3a&HFF&");
                                }
                                Layer::Glow if lit && !style.palette.is_empty() => {
                                    on.push_str(&format!("\\3c{hl}"));
                                    off.push_str(&format!("\\3c{}", ass_color(&style.glow_color)));
                                }
                                _ => {}
                            }
                        }
                        if style.mode == "karaoke" {
                            let w = &chunk[j];
                            let until = chunk.get(j + 1).map(|n| n.start).unwrap_or(w.end);
                            on.push_str(&format!("\\kf{}", ((until - w.start).max(0.01) * 100.0).round() as u64));
                            if *layer != Layer::Box {
                                off.clear();
                            }
                        }
                        if on.is_empty() { t.clone() } else if off.is_empty() { format!("{{{on}}}{t}") } else { format!("{{{on}}}{t}{{{off}}}") }
                    })
                    .collect();
                // A box behind the whole line has to cover the spaces too.
                let body = if *layer == Layer::Box && style.boxed == "line" { format!("{{\\3a&H00&}}{}", joined(&texts, &gaps)) } else { joined(&body, &gaps) };
                let ghosts: &[(f64, &str)] = if *layer == Layer::Ghost { &[(-1.0, "&H003C2BFF"), (1.0, "&H00FFE600")] } else { &[(0.0, "")] };
                for (dx, tint) in ghosts {
                    let x = 540.0 + dx * style.split;
                    let base = match layer {
                        Layer::Box => "\\1a&HFF&\\3a&HFF&".to_string(),
                        Layer::Glow => format!("\\1a&HFF&\\4a&HFF&\\bord{:.0}\\blur{:.0}\\3c{}", style.glow * 0.8, style.glow, ass_color(&style.glow_color)),
                        Layer::Ghost => format!("\\c{tint}\\bord0\\shad0"),
                        Layer::Text => String::new(),
                    };
                    let place = arrive(style, x, fi == 0, (*we - *ws) * 1000.0);
                    let style_name = if *layer == Layer::Box { "Box" } else { "Default" };
                    out.push_str(&format!("Dialogue: {li},{},{},{style_name},,0,0,0,,{{\\an5{place}{base}}}{body}\n", ass_time(*ws), ass_time(*we)));
                }
            }
        }
    }
    out
}

/// Position, lean, and how the caption moves in. Only its first word's event moves.
fn arrive(style: &CaptionStyle, x: f64, first: bool, ms: f64) -> String {
    let (y, lean) = (style.safe_y_px, style.tilt);
    let mut s = if first && style.motion == "rise" { format!("\\move({x:.0},{},{x:.0},{y},0,{:.0})\\fad(80,0)", y + 46, ms.min(130.0)) } else { format!("\\pos({x:.0},{y})") };
    if lean != 0.0 {
        s.push_str(&format!("\\frz{lean:.1}"));
    }
    if first {
        let t = |of: f64| (ms.min(200.0) * of).round();
        match style.motion.as_str() {
            "slam" => s.push_str(&format!("\\fscx165\\fscy165\\t(0,{},\\fscx100\\fscy100)", t(0.55))),
            "bounce" => s.push_str(&format!("\\fscx62\\fscy62\\t(0,{},\\fscx114\\fscy114)\\t({},{},\\fscx100\\fscy100)", t(0.5), t(0.5), t(0.9))),
            _ => {}
        }
    }
    if style.motion == "shake" {
        let t = |of: f64| (ms.min(240.0) * of).round();
        s.push_str(&format!("\\t(0,{},\\frz{:.1})\\t({},{},\\frz{:.1})\\t({},{},\\frz{:.1})", t(0.25), lean + 3.0, t(0.25), t(0.65), lean - 3.0, t(0.65), t(1.0), lean));
    }
    s
}

/// Add one more style, next to the others. Never by the events: a packed font sits right before them,
/// and anything put there is read as part of the font.
pub fn add_style(ass: &str, style: &str) -> String {
    ass.replacen("\nStyle: ", &format!("\nStyle: {style}\nStyle: "), 1)
}

/// Add the opening words to a subtitle file: a label near the top for the first `secs` seconds.
pub fn with_opener(ass: &str, text: &str, secs: f64, style: &CaptionStyle) -> String {
    let shown = |w: &str| {
        let w = ass_escape(&if style.censor && is_profane(w, style) { mask_word(w) } else { w.to_string() });
        let ps: Vec<String> = pieces(&w).into_iter().map(String::from).collect();
        joined(&ps, &joints(&ps, 10.0))
    };
    let text = text.split_whitespace().map(shown).collect::<Vec<_>>().join(" ");
    // Cream label, dark words, so it never reads as one more caption.
    let look = format!("Opener,{},84,&H0019102A,&H0019102A,&H00CFE3F6,&H00CFE3F6,-1,0,0,0,100,100,0,0,3,20,0,8,110,110,330,-1", style.font.replace(',', " "));
    let out = add_style(ass, &look);
    format!("{out}Dialogue: 5,{},{},Opener,,0,0,0,,{{\\fad(90,180)}}{}\n", ass_time(0.0), ass_time(secs), text)
}

/// SubRip captions (for platform uploads), censored like the burned-in captions.
pub fn build_srt(words: &[Word], style: &CaptionStyle) -> String {
    let mut out = String::new();
    for (i, chunk) in chunk_words(words, style.words_per_chunk.max(4), 0.8).iter().enumerate() {
        let text: Vec<String> = chunk
            .iter()
            .map(|w| if style.censor && is_profane(&w.text, style) { mask_word(w.text.trim()) } else { w.text.trim().to_string() })
            .collect();
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            srt_time(chunk[0].start),
            srt_time(chunk.last().map(|w| w.end).unwrap_or(chunk[0].start + 0.5)),
            join_words(text.iter().map(String::as_str))
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// Speech-to-text
// ---------------------------------------------------------------------------

/// Parse OpenAI-compatible `verbose_json` (word timestamps, or segments split proportionally).
pub fn parse_openai_transcription(v: &Value) -> Transcript {
    let mut words: Vec<Word> = v["words"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|w| {
                    Some(Word {
                        start: w["start"].as_f64()?,
                        end: w["end"].as_f64()?,
                        text: w["word"].as_str().or_else(|| w["text"].as_str())?.trim().to_string(),
                    })
                })
                .filter(|w| !w.text.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if words.is_empty()
        && let Some(segs) = v["segments"].as_array() {
            for s in segs {
                let (Some(st), Some(en), Some(txt)) = (s["start"].as_f64(), s["end"].as_f64(), s["text"].as_str()) else {
                    continue;
                };
                words.extend(split_segment(st, en, txt));
            }
        }
    let heard = words.len();
    let words = without_sound_notes(words, v["language"].as_str().unwrap_or(""));
    let text = if words.len() == heard { v["text"].as_str().unwrap_or("").trim().to_string() } else { join_words(words.iter().map(|w| w.text.as_str())) };
    Transcript {
        text,
        language: v["language"].as_str().unwrap_or("").to_string(),
        engine: String::new(),
        words,
    }
}

/// Take out what a listener writes about sounds: `[MUSIC PLAYING]`, `(crowd cheering)`, `*laughs*`, `♪`.
fn without_sound_notes(words: Vec<Word>, language: &str) -> Vec<Word> {
    // Longer than this and it was somebody talking.
    const LONGEST: usize = 6;
    let sayable = CaptionStyle { language: language_code(language).unwrap_or_default().into(), ..CaptionStyle::default() };
    let mut out = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let t = words[i].text.trim();
        let close = match t.chars().next() {
            Some('[') => Some(']'),
            Some('(') => Some(')'),
            Some('（') => Some('）'),
            Some('【') => Some('】'),
            // Not a swear word that was starred out.
            Some('*') if t.chars().nth(1).is_some_and(char::is_alphabetic) => Some('*'),
            _ => None,
        };
        let last = close.and_then(|c| (i..words.len().min(i + LONGEST)).find(|&k| words[k].text.trim_end_matches(['.', ',', '!', '?', ':']).trim_end().ends_with(c)));
        match last {
            // Swearing in brackets was said, and has to be bleeped.
            Some(k) if !words[i..=k].iter().any(|w| is_profane(&w.text, &sayable)) => i = k + 1,
            _ => {
                let said = !t.starts_with('[') || is_profane(t, &sayable);
                if said && !(t.contains(['♪', '♫', '♬', '♩', '🎵', '🎶']) && normalize_token(t).is_empty()) {
                    out.push(words[i].clone());
                }
                i += 1;
            }
        }
    }
    out
}

/// Evenly distribute a segment's duration across its words, weighted by length.
pub fn split_segment(start: f64, end: f64, text: &str) -> Vec<Word> {
    let toks: Vec<&str> = text.split_whitespace().collect();
    let total: usize = toks.iter().map(|t| t.chars().count().max(1)).sum();
    let mut out = Vec::new();
    let mut t = start;
    let span = (end - start).max(0.0);
    for tok in toks {
        let d = span * tok.chars().count().max(1) as f64 / total.max(1) as f64;
        out.push(Word { start: t, end: t + d, text: tok.to_string() });
        t += d;
    }
    out
}

/// Parse whisper.cpp `-oj` output produced with `-ml 1 -sow` (≈ one word per segment).
pub fn parse_whisper_cpp_json(v: &Value) -> Transcript {
    let mut words = Vec::new();
    for seg in v["transcription"].as_array().cloned().unwrap_or_default() {
        let txt = seg["text"].as_str().unwrap_or("").trim().to_string();
        let (Some(from), Some(to)) = (seg["offsets"]["from"].as_f64(), seg["offsets"]["to"].as_f64()) else {
            continue;
        };
        // Half a letter, when it was cut in two.
        let txt = txt.trim_matches('\u{fffd}').to_string();
        if txt.is_empty() {
            continue;
        }
        let (s, e) = (from / 1000.0, to / 1000.0);
        if txt.split_whitespace().count() > 1 {
            words.extend(split_segment(s, e, &txt));
        } else {
            words.push(Word { start: s, end: e, text: txt });
        }
    }
    let words = without_sound_notes(words, v["result"]["language"].as_str().unwrap_or(""));
    let text = join_words(words.iter().map(|w| w.text.as_str()));
    Transcript {
        text,
        language: v["result"]["language"].as_str().unwrap_or("").to_string(),
        engine: "whisper.cpp".into(),
        words,
    }
}

/// Where the transcript cache for `media` lives (keyed by size + mtime).
pub fn transcript_cache_path(media: &Path) -> PathBuf {
    let meta = std::fs::metadata(media).ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stem = media.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "media".into());
    media.with_file_name(format!(".{stem}.{len}-{mtime}.transcript.json"))
}

/// Languages the listener knows, by code and by the name some servers answer with.
const LANGUAGES: &[(&str, &str)] = &[
    ("en", "english"), ("es", "spanish"), ("pt", "portuguese"), ("fr", "french"), ("de", "german"), ("it", "italian"), ("nl", "dutch"), ("pl", "polish"), ("tr", "turkish"), ("ru", "russian"), ("uk", "ukrainian"),
    ("ar", "arabic"), ("hi", "hindi"), ("bn", "bengali"), ("id", "indonesian"), ("vi", "vietnamese"), ("th", "thai"), ("ja", "japanese"), ("ko", "korean"), ("zh", "chinese"), ("sv", "swedish"), ("da", "danish"),
    ("no", "norwegian"), ("fi", "finnish"), ("el", "greek"), ("cs", "czech"), ("sk", "slovak"), ("hu", "hungarian"), ("ro", "romanian"), ("bg", "bulgarian"), ("hr", "croatian"), ("sr", "serbian"), ("he", "hebrew"),
    ("fa", "persian"), ("ur", "urdu"), ("ta", "tamil"), ("te", "telugu"), ("ms", "malay"), ("tl", "tagalog"), ("ca", "catalan"), ("my", "myanmar"), ("km", "khmer"), ("lo", "lao"),
];

/// "es", "es-MX" and "Spanish" are all "es". `None` for anything else.
pub fn language_code(language: &str) -> Option<&'static str> {
    let l = language.trim().to_lowercase();
    let short = l.split(['-', '_']).next().unwrap_or("");
    LANGUAGES.iter().find(|(code, name)| *code == short || *name == l).map(|(code, _)| *code)
}

/// The language written down for a file: the one somebody picked, or the one that was heard in it.
/// Kept next to the file, and named so it goes when the file's transcripts go.
fn language_path(media: &Path) -> PathBuf {
    cache_path(media, Some("language"), None)
}

/// What's spoken in this file, as a code like "es". `None` when nobody said and it wasn't clear.
pub fn language_of(media: &Path) -> Option<String> {
    let v: Value = serde_json::from_slice(&std::fs::read(language_path(media)).ok()?).ok()?;
    language_code(v["language"].as_str()?).map(String::from)
}

/// Say what's spoken in this file, or `None` to have it worked out again. The next listen uses it;
/// what was heard in another language stays, so switching back is instant.
/// `None` is written down too: words heard as English before CutLoop could tell would win otherwise.
pub fn set_language(media: &Path, language: Option<&str>) -> Result<(), String> {
    let path = language_path(media);
    match language.map(str::trim).filter(|l| !l.is_empty()) {
        None => std::fs::write(&path, json!({"language": ""}).to_string()).map_err(|e| format!("Couldn't forget the language: {e}")),
        Some(l) => {
            let code = language_code(l).ok_or("CutLoop doesn't know that language.")?;
            std::fs::write(&path, json!({"language": code}).to_string()).map_err(|e| format!("Couldn't save the language: {e}"))
        }
    }
}

/// The language to listen in. When somebody asked for it to be worked out again, that happens here,
/// before anything heard earlier is used.
async fn language_now(media: &Path, near: Option<(f64, f64)>) -> Option<String> {
    let known = language_of(media);
    let path = language_path(media);
    if known.is_some() || !path.exists() {
        return known;
    }
    let _ = std::fs::remove_file(&path);
    work_out_language(media, near).await
}

/// Where words are kept. English keeps the plain name, so everything heard before there was a choice still counts.
fn cache_path(media: &Path, language: Option<&str>, part: Option<(f64, f64)>) -> PathBuf {
    let whole = transcript_cache_path(media);
    let name = whole.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let base = name.trim_end_matches(".transcript.json");
    let own = language.filter(|l| *l != "en").map(|l| format!(".{l}")).unwrap_or_default();
    whole.with_file_name(match part {
        Some((from, to)) => format!("{base}{own}.{from:.0}-{to:.0}.part.json"),
        None => format!("{base}{own}.transcript.json"),
    })
}

/// Words heard before, if they were heard in the right language.
async fn heard_before(media: &Path, language: Option<&str>, part: Option<(f64, f64)>) -> Option<Transcript> {
    if let Some(l) = language.filter(|l| *l != "en")
        && let Some(t) = cached(&cache_path(media, Some(l), part)).await
    {
        return Some(t);
    }
    let t = cached(&cache_path(media, None, part)).await?;
    let is = language_code(&t.language).unwrap_or("en");
    language.is_none_or(|l| l == is).then_some(t)
}

async fn extract_wav(media: &Path, dest: &Path, from: f64, len: f64) -> Result<(), String> {
    let out = crate::util::tokio_cmd("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-ss", &format!("{from:.3}"), "-t", &format!("{len:.3}"), "-i"])
        .arg(media)
        // A gap in the sound becomes silence, or every word after it would come out early.
        .args(["-vn", "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(dest)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("ffmpeg not available: {e}"))?;
    if !out.status.success() {
        return Err(format!("Audio extraction failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    Ok(())
}

async fn transcribe_openai(wav: &Path, language: Option<&str>) -> Result<Transcript, String> {
    let s = load_settings();
    let url = format!("{}/audio/transcriptions", s.stt_base_url.trim_end_matches('/'));
    let bytes = tokio::fs::read(wav).await.map_err(|e| e.to_string())?;
    let part = multipart::Part::bytes(bytes).file_name("audio.wav").mime_str("audio/wav").map_err(|e| e.to_string())?;
    let mut form = multipart::Form::new()
        .part("file", part)
        .text("model", s.stt_model.clone())
        .text("response_format", "verbose_json")
        .text("timestamp_granularities[]", "word");
    if let Some(l) = language {
        form = form.text("language", l.to_string());
    }
    let client = reqwest::Client::builder().timeout(Duration::from_secs(900)).build().map_err(|e| e.to_string())?;
    let mut req = client.post(&url).multipart(form);
    if !s.stt_api_key.is_empty() {
        req = req.bearer_auth(&s.stt_api_key);
    }
    let resp = req.send().await.map_err(|e| format!("STT endpoint unreachable ({url}): {e}"))?;
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("STT HTTP {code}: {}", body.chars().take(200).collect::<String>()));
    }
    let raw = resp.bytes().await.map_err(|e| format!("STT answer broke off: {e}"))?;
    let v: Value = serde_json::from_str(&String::from_utf8_lossy(&raw)).map_err(|e| format!("STT returned non-JSON: {e}"))?;
    let mut t = parse_openai_transcription(&v);
    t.engine = format!("openai-compatible:{}", s.stt_model);
    Ok(t)
}

async fn transcribe_whisper_cpp(wav: &Path, language: Option<&str>) -> Result<Transcript, String> {
    let s = load_settings();
    if s.whisper_cpp_model.trim().is_empty() {
        return Err("WHISPER_CPP_MODEL is not set".into());
    }
    let out_base = wav.with_extension("wcpp");
    let ran = crate::util::tokio_cmd(&s.whisper_cpp_bin)
        .args(["-m", &s.whisper_cpp_model, "-f"])
        .arg(wav)
        // Without `-l` it takes everything for English.
        .args(["-l", language.unwrap_or("auto"), "-ml", "1", "-sow", "-oj", "-of"])
        .arg(&out_base)
        .kill_on_drop(true)
        .output()
        .await;
    if let Some(why) = crate::installer::listener_trouble(&s.whisper_cpp_bin, ran.as_ref().map(|o| o.status)) {
        tracing::warn!(program = %s.whisper_cpp_bin, "the listener can't start: {ran:?}");
        return Err(why.into());
    }
    let out = ran.map_err(|e| format!("whisper.cpp binary '{}' not runnable: {e}", s.whisper_cpp_bin))?;
    if !out.status.success() {
        return Err(format!("whisper.cpp failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(300).collect::<String>()));
    }
    let json_path = PathBuf::from(format!("{}.json", out_base.display()));
    let raw = tokio::fs::read(&json_path).await.map_err(|e| format!("whisper.cpp JSON missing: {e}"))?;
    let _ = tokio::fs::remove_file(&json_path).await;
    // It can cut a letter in two. That spoils one letter, not everything that was said.
    let v: Value = serde_json::from_str(&String::from_utf8_lossy(&raw)).map_err(|e| e.to_string())?;
    Ok(parse_whisper_cpp_json(&v))
}

/// Up to 1.8.0, saving the settings page also saved this address, server or not.
const OLD_STT_URL: &str = "http://127.0.0.1:8080/v1";

/// Has somebody set up a server? The old address only counts if something answers there.
fn has_server(url: &str) -> bool {
    !url.is_empty() && (url.trim_end_matches('/') != OLD_STT_URL || std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], 8080)), Duration::from_millis(200)).is_ok())
}

/// Is there something to listen with: the installed listener, or a server somebody set up?
pub fn stt_configured() -> bool {
    let s = load_settings();
    match s.stt_provider.as_str() {
        "none" | "off" | "disabled" => false,
        "whisper_cpp" => crate::installer::whisper_ready(),
        "openai" => !s.stt_base_url.is_empty(),
        _ => crate::installer::whisper_ready() || has_server(&s.stt_base_url),
    }
}

/// Long recordings are heard ten minutes at a time, so memory stays flat and a crash loses little.
const PIECE_SEC: f64 = 600.0;
/// Each piece hears a little past its edges, so a word on the seam is whole in one of them.
const SEAM_SEC: f64 = 3.0;

async fn cached(path: &Path) -> Option<Transcript> {
    serde_json::from_str(&tokio::fs::read_to_string(path).await.ok()?).ok()
}

/// How much is listened to when working out the language.
const SAMPLE_SEC: f64 = 30.0;
/// Fewer words than this in a sample is music or a quiet spot, which says nothing about the language.
const SAMPLE_WORDS: usize = 12;

/// Work out what's spoken from a few short samples, and write it down. Two have to agree, so one song
/// doesn't decide for a whole stream. `near` is the part somebody wants, which is tried first.
/// A server works it out by itself, and so does the listener for something short.
async fn work_out_language(media: &Path, near: Option<(f64, f64)>) -> Option<String> {
    let s = load_settings();
    let own = s.stt_provider == "whisper_cpp" || (s.stt_provider != "openai" && !has_server(&s.stt_base_url));
    if !own || s.whisper_cpp_model.ends_with(".en.bin") {
        return None;
    }
    let m = media.to_path_buf();
    let dur = tokio::task::spawn_blocking(move || crate::probes::media_duration(&m)).await.unwrap_or(0.0);
    if dur < SAMPLE_SEC * 3.0 {
        return None;
    }
    let spots = near.map(|(a, b)| (a + b) / 2.0).into_iter().chain([0.35, 0.6, 0.15, 0.8].map(|p| p * dur));
    let mut votes: Vec<&str> = Vec::new();
    for mid in spots {
        if near.is_none() {
            crate::calm::wait().await;
        }
        let from = (mid - SAMPLE_SEC / 2.0).clamp(0.0, dur - SAMPLE_SEC);
        // If this doesn't work, the real listen won't either, and that one says why.
        let t = hear(media, from, from + SAMPLE_SEC, None).await.ok()?;
        let Some(code) = language_code(&t.language).filter(|_| t.words.len() >= SAMPLE_WORDS) else { continue };
        let sure = votes.contains(&code);
        votes.push(code);
        if sure {
            votes = vec![code];
            break;
        }
    }
    let code = votes.first()?;
    note_language(media, code);
    Some(code.to_string())
}

/// Write down what was heard, unless somebody picked a language in the meantime.
fn note_language(media: &Path, code: &str) {
    if language_of(media).is_none()
        && let Err(e) = set_language(media, Some(code))
    {
        tracing::warn!(error = %e, "the language wasn't kept");
    }
}

/// After a listen that had to find the language itself: keep it for the next one, if enough was said.
fn learn_language(media: &Path, known: Option<String>, t: &Transcript) -> Option<String> {
    if known.is_some() || t.words.len() < SAMPLE_WORDS {
        return known;
    }
    let code = language_code(&t.language)?;
    note_language(media, code);
    Some(code.to_string())
}

/// Transcribe a media file with word timestamps (cached next to the media, keyed by size+mtime).
pub async fn transcribe(media: &Path) -> Result<Transcript, String> {
    transcribe_with(media, |_| ()).await
}

/// Like [`transcribe`], telling `heard` what share is done (0..1) after every piece.
pub async fn transcribe_with(media: &Path, heard: impl Fn(f64)) -> Result<Transcript, String> {
    let mut lang = language_now(media, None).await;
    if let Some(t) = heard_before(media, lang.as_deref(), None).await {
        return Ok(t);
    }
    if lang.is_none() {
        lang = work_out_language(media, None).await;
    }
    let m = media.to_path_buf();
    let dur = tokio::task::spawn_blocking(move || crate::probes::media_duration(&m)).await.unwrap_or(0.0);
    let result = if dur <= PIECE_SEC * 1.5 {
        let t = hear(media, 0.0, 1e6, lang.as_deref()).await?;
        lang = learn_language(media, lang, &t);
        t
    } else {
        let pieces = (dur / PIECE_SEC).round().max(1.0) as usize;
        let mut all = Transcript::default();
        let mut parts = Vec::new();
        let mut before = None;
        for i in 0..pieces {
            crate::calm::wait().await;
            let (from, to) = (i as f64 * PIECE_SEC, if i + 1 == pieces { dur } else { (i + 1) as f64 * PIECE_SEC });
            // English pieces and ones from before the language was clear have the plain name.
            parts.push(cache_path(media, None, Some((from, to))));
            let t = match heard_before(media, lang.as_deref(), Some((from, to))).await {
                Some(t) => t,
                None => {
                    let t = hear(media, (from - SEAM_SEC).max(0.0), if i + 1 == pieces { 1e6 } else { to + SEAM_SEC }, lang.as_deref()).await?;
                    let _ = tokio::fs::write(cache_path(media, lang.as_deref(), Some((from, to))), serde_json::to_vec(&t).unwrap_or_default()).await;
                    t
                }
            };
            // Two pieces have to agree: a stream often starts with music, which is no language to go by.
            if t.words.len() >= SAMPLE_WORDS {
                let now = language_code(&t.language);
                if now.is_some() && now == before {
                    lang = learn_language(media, lang, &t);
                }
                before = now;
            }
            parts.push(cache_path(media, lang.as_deref(), Some((from, to))));
            if all.language.is_empty() && !t.words.is_empty() {
                all.language = t.language;
            }
            all.engine = t.engine;
            join_piece(&mut all.words, t.words, from, if i + 1 == pieces { f64::MAX } else { to });
            heard((i + 1) as f64 / pieces as f64);
        }
        all.text = join_words(all.words.iter().map(|w| w.text.as_str()));
        if let Some(l) = &lang {
            all.language = l.clone();
        }
        for p in parts {
            let _ = tokio::fs::remove_file(p).await;
        }
        all
    };
    if let Ok(raw) = serde_json::to_string(&result) {
        let _ = tokio::fs::write(cache_path(media, lang.as_deref(), None), raw).await;
    }
    Ok(result)
}

/// Keep a piece's own words: the ones whose middle is inside it.
fn join_piece(all: &mut Vec<Word>, piece: Vec<Word>, from: f64, to: f64) {
    let last = all.last().map(|w| (normalize_token(&w.text), w.start));
    let mine = piece.into_iter().filter(|w| { let mid = (w.start + w.end) / 2.0; mid >= from && mid < to });
    // Two listens can disagree by a hair about a word on the seam.
    all.extend(mine.skip_while(|w| last.as_ref().is_some_and(|(t, s)| (w.start - s).abs() < 0.3 && normalize_token(&w.text) == *t)));
}

/// Just the words between two times. Uses the whole transcript when there is one, and otherwise
/// listens to that part only: a 30-second clip shouldn't need a five-hour listen.
pub async fn transcribe_part(media: &Path, start: f64, end: f64) -> Result<Transcript, String> {
    let within = |mut t: Transcript| {
        t.words.retain(|w| w.end > start - 0.5 && w.start < end + 0.5);
        t.text = join_words(t.words.iter().map(|w| w.text.as_str()));
        t
    };
 
    let (from, to) = ((start - 2.0).max(0.0).floor(), (end + 2.0).ceil());
    let mut lang = language_now(media, Some((from, to))).await;
    for part in [None, Some((from, to))] {
        if let Some(t) = heard_before(media, lang.as_deref(), part).await {
            return Ok(within(t));
        }
    }
    if lang.is_none() {
        lang = work_out_language(media, Some((from, to))).await;
    }
    let t = hear(media, from, to, lang.as_deref()).await?;
    lang = learn_language(media, lang, &t);
    let _ = tokio::fs::write(cache_path(media, lang.as_deref(), Some((from, to))), serde_json::to_vec(&t).unwrap_or_default()).await;
    Ok(within(t))
}

/// "five" and "-star" are one word on screen.
fn whole_words(words: Vec<Word>) -> Vec<Word> {
    let mut out: Vec<Word> = Vec::with_capacity(words.len());
    for w in words {
        let t = w.text.trim();
        match out.last_mut() {
            Some(p) if t.starts_with('-') && t.chars().nth(1).is_some_and(char::is_alphanumeric) && w.start - p.end < 0.15 => {
                p.text = format!("{}{t}", p.text.trim_end());
                p.end = w.end;
            }
            _ => out.push(w),
        }
    }
    out
}

/// Listen to one stretch, with word times on the media's own clock. Without a language the listener
/// works it out from the first half minute.
async fn hear(media: &Path, from: f64, to: f64, language: Option<&str>) -> Result<Transcript, String> {
    let s = load_settings();
    if matches!(s.stt_provider.as_str(), "none" | "off" | "disabled") {
        return Err("Speech-to-text disabled (STT_PROVIDER=none)".into());
    }
    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let wav = tmp.path().join("audio.wav");
    extract_wav(media, &wav, from, to - from).await?;

    let mut result = match s.stt_provider.as_str() {
        "openai" => transcribe_openai(&wav, language).await,
        "whisper_cpp" => transcribe_whisper_cpp(&wav, language).await,
        _ if s.stt_base_url.is_empty() => transcribe_whisper_cpp(&wav, language).await,
        _ => match transcribe_openai(&wav, language).await {
            Ok(t) => Ok(t),
            Err(http_err) => transcribe_whisper_cpp(&wav, language)
                .await
                .map_err(|cli_err| format!("No STT backend available. HTTP: {http_err} | whisper.cpp: {cli_err}")),
        },
    }?;
    result.words = split_runs(whole_words(result.words));
    // Whatever it calls the language, it was asked for this one.
    if let Some(l) = language.or_else(|| language_code(&result.language)) {
        result.language = l.into();
    }
    for w in &mut result.words {
        w.start += from;
        w.end += from;
    }
    Ok(result)
}

/// Summary used by the Studio + publisher.
pub fn transcript_summary(t: &Transcript) -> Value {
    json!({"engine": t.engine, "language": t.language, "words": t.words.len(), "text": t.text.chars().take(4000).collect::<String>()})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: f64, e: f64, t: &str) -> Word {
        Word { start: s, end: e, text: t.into() }
    }

    #[test]
    fn color_and_time_formatting() {
        assert_eq!(ass_color("#FFE600"), "&H0000E6FF");
        assert_eq!(ass_color("#112233"), "&H00332211");
        assert_eq!(ass_color("nope"), "&H00FFFFFF");
        assert_eq!(ass_time(3723.456), "1:02:03.46");
        assert_eq!(ass_time(-1.0), "0:00:00.00");
        assert_eq!(srt_time(61.005), "00:01:01,005");
    }

    #[test]
    fn profanity_detection_and_masking() {
        let st = CaptionStyle::default();
        for bad in ["fuck", "Fucking!", "motherfucker", "shit,", "bullshit", "asshole", "BITCH"] {
            assert!(is_profane(bad, &st), "{bad} should be censored");
        }
        for ok in ["class", "pass", "assume", "shitake", "hello", "damn", "Scunthorpe"] {
            assert!(!is_profane(ok, &st), "{ok} should be allowed");
        }
        let strict = CaptionStyle { censor_level: "strict".into(), ..CaptionStyle::default() };
        assert!(is_profane("damn", &strict) && is_profane("hell", &strict));
        for ok in ["Who're", "who\u{2019}re", "he'll", "He\u{2019}ll,"] {
            assert!(!is_profane(ok, &strict), "{ok} is two ordinary words");
        }
        let custom = CaptionStyle { profanity_extra: vec!["frick".into()], profanity_allow: vec!["ass".into()], ..CaptionStyle::default() };
        assert!(is_profane("Frick!", &custom));
        assert!(!is_profane("ass", &custom));
        assert_eq!(mask_word("fuck!"), "f***!");
        assert_eq!(mask_word("\"shit\""), "\"s***\"");
        assert_eq!(mask_word("big-ass"), "b**-a**");
    }

    #[test]
    fn slurs_and_disguised_swearing_are_caught() {
        let st = CaptionStyle::default();
        for bad in ["nigga", "Niggers!", "faggot", "retarded", "f*cking", "f**k", "sh*t", "f***ing", "f***", "****", "big-ass", "bitch-ass", "fuck-up", "holy-shit", "asses", "dumbasses", "fuckboy", "clusterfuck", "bitch's", "shit'll", "fuckin\u{2019}"] {
            assert!(is_profane(bad, &st), "{bad} should be censored");
        }
        for ok in ["Scunthorpe", "class", "snigger", "raccoon", "Niger", "Nigeria", "assassin", "5*3", "*laughs*", "*sighs", "well-known", "what's", "*", "..."] {
            assert!(!is_profane(ok, &st), "{ok} should be allowed");
        }
        let kind = CaptionStyle { profanity_allow: vec!["bigass".into(), "retard".into(), "sh*t".into()], ..st };
        assert!(["big-ass", "retard", "sh*t"].iter().all(|w| !is_profane(w, &kind)));
    }

    #[test]
    fn every_language_has_its_own_list() {
        let of = |l: &str| CaptionStyle { language: l.into(), censor_level: "strict".into(), ..CaptionStyle::default() };
        // The same letters, a slur in one language and an everyday word in another.
        assert!(is_profane("retard", &of("en")) && is_profane("retard", &of("")) && !is_profane("retard", &of("fr")));
        assert!(is_profane("negro", &of("it")) && !is_profane("negro", &of("es")) && !is_profane("negro", &of("pt")));
        assert!(is_profane("dick", &of("en")) && !is_profane("dick", &of("de")) && !is_profane("hell", &of("de")));
        for (l, bad) in [("es", "¡Mierda!"), ("es", "maricón"), ("fr", "putain,"), ("fr", "pédé"), ("pt", "caralho"), ("de", "Scheiße"), ("ru", "блядь"), ("es", "fucking"), ("fr", "nigga"), ("ja", "nigga"), ("sv", "faggot"), ("fr", "l'enculé"), ("fr", "d\u{2019}enculés")] {
            assert!(is_profane(bad, &of(l)), "{bad} in {l}");
        }
        assert!(is_slur("PÉDÉ", "fr") && !is_slur("merde", "fr") && !is_slur("fuck", "en"));
        // A listed word that isn't lower case would never be found.
        for (_, words) in SWEARS.iter().chain(SLURS).chain(ORDINARY) {
            assert!(words.iter().all(|w| normalize_token(w) == *w), "{words:?}");
        }
        assert_eq!([language_code("Spanish"), language_code("pt-BR"), language_code("EN"), language_code("und"), language_code("")], [Some("es"), Some("pt"), Some("en"), None, None]);
    }

    #[test]
    fn sound_notes_are_not_speech() {
        let left = |t: &str| {
            let words = t.split(' ').enumerate().map(|(i, x)| w(i as f64, i as f64 + 0.5, x)).collect();
            join_words(without_sound_notes(words, "en").iter().map(|w| w.text.as_str()))
        };
        assert_eq!(left("he [MUSIC PLAYING] won (crowd cheering) *laughs* ♪ now"), "he won now");
        assert_eq!(left("(unclosed remark about the whole long round we lost)"), "(unclosed remark about the whole long round we lost)");
        assert_eq!(left("(so that was"), "(so that was");
        // Anything that has to be bleeped stays.
        assert_eq!(left("oh **** that f*** (holy shit) [fuck] f***ing 5*3"), "oh **** that f*** (holy shit) [fuck] f***ing 5*3");
        let es = parse_openai_transcription(&json!({"language": "spanish", "words": [{"word": "(mierda)", "start": 0.0, "end": 0.3}, {"word": "(risas)", "start": 0.3, "end": 0.7}]}));
        assert_eq!(es.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["(mierda)"]);
        let oa = parse_openai_transcription(&json!({"text": "(gunshots firing) go", "words": [{"word": "(gunshots", "start": 0.0, "end": 0.3}, {"word": "firing)", "start": 0.3, "end": 0.7}, {"word": "go", "start": 1.0, "end": 1.2}]}));
        assert_eq!((oa.text.as_str(), oa.words.len()), ("go", 1));
    }

    #[test]
    fn sentences_without_spaces_become_short_pieces() {
        let ja = "今日は本当にYouTubeで面白いゲームをやっていきます。よろしくお願いします！";
        let ps = pieces(ja);
        assert_eq!(ps.concat(), ja);
        assert!(ps.iter().all(|p| p.contains("YouTube") || p.chars().count() <= 7), "{ps:?}");
        assert!(ps.iter().any(|p| p.contains("YouTube")) && ps.iter().any(|p| p.ends_with('。')), "{ps:?}");
        // Marks stay on their letters, and a vowel written first stays with what it belongs to.
        let th = "วันนี้เราจะเล่นเกมที่สนุกมากกันนะครับ";
        let ps = pieces(th);
        assert!(ps.len() > 3 && ps.concat() == th, "{ps:?}");
        assert!(ps.iter().all(|p| !p.starts_with(follows) && !p.ends_with(leads)), "{ps:?}");
        for whole in ["hello", "supercalifragilistic", "مرحبا", "안녕하세요여러분", "勝った", ""] {
            assert_eq!(pieces(whole), [whole]);
        }
        let split = split_runs(vec![w(1.0, 5.0, "今日は本当に面白い")]);
        assert!(split.len() > 1 && split[0].start == 1.0 && (split[split.len() - 1].end - 5.0).abs() < 1e-9);
        assert!(split.windows(2).all(|p| p[0].end == p[1].start));
        assert_eq!(join_words(["今日は", "本当", "ok", "go"]), "今日は本当ok go");
        // A full-width stop ends a caption too.
        assert_eq!(chunk_words(&[w(0.0, 0.2, "勝った。"), w(0.2, 0.4, "次")], 3, 0.65).len(), 2);
    }

    #[test]
    fn captions_without_spaces_get_their_own_line_breaks() {
        let words = split_runs(vec![w(0.0, 3.0, "今日は本当に面白いゲーム")]);
        for look in [json!({}), json!({"style": "white"}), json!({"boxed": "line", "font_size": 160})] {
            let ass = build_ass(&words, &CaptionStyle::from_value(&look));
            assert!(ass.contains("\\N"), "{ass}");
        }
        assert!(!build_ass(&[w(0.0, 0.5, "extraordinarily"), w(0.5, 1.0, "long"), w(1.0, 1.5, "words")], &CaptionStyle::default()).contains("\\N"));
        assert!(build_srt(&words, &CaptionStyle::default()).contains("今日は本当に面白い"));
    }

    #[test]
    fn a_pause_does_not_swallow_the_word_before_it() {
        // "shit", then 1.2 s of silence, written down as one long word. The silence was cut out.
        let words = vec![w(0.5, 0.8, "oh"), w(0.8, 2.4, "shit"), w(2.4, 2.6, "he"), w(2.6, 3.0, "won")];
        let cut = [Segment { src_start: 0.0, src_end: 1.28, speed: 1.0 }, Segment { src_start: 2.32, src_end: 3.2, speed: 1.0 }];
        let shown = map_words_to_timeline(&without_tails(words.clone()), &cut);
        assert_eq!(shown.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["oh", "shit", "he", "won"]);
        let bad = censor_intervals(&audible_on_timeline(&words, &cut), &CaptionStyle::default());
        assert_eq!(bad.len(), 1);
        assert!(bad[0].0 <= 0.8 && bad[0].1 >= 1.28, "{bad:?}");
        // Written down with no length at all, it's still on screen.
        assert_eq!(map_words_to_timeline(&without_tails(vec![w(0.5, 0.5, "gg")]), &cut).len(), 1);
    }

    #[test]
    fn half_a_letter_does_not_spoil_a_word() {
        let t = parse_whisper_cpp_json(&json!({"transcription": [{"offsets": {"from": 0, "to": 300}, "text": " \u{fffd}\u{fffd}"}, {"offsets": {"from": 300, "to": 600}, "text": "勝\u{fffd}"}]}));
        assert_eq!(t.text, "勝");
    }

    #[test]
    fn censor_intervals_pad_and_merge() {
        let st = CaptionStyle::default();
        let words = vec![w(1.0, 1.3, "what"), w(1.3, 1.6, "the"), w(1.6, 1.9, "fuck"), w(1.92, 2.2, "shit"), w(5.0, 5.3, "fine")];
        let iv = censor_intervals(&words, &st);
        assert_eq!(iv.len(), 1, "adjacent bleeps merge");
        assert!((iv[0].0 - 1.56).abs() < 1e-9 && (iv[0].1 - 2.24).abs() < 1e-9);
        let off = CaptionStyle { censor: false, ..CaptionStyle::default() };
        assert!(censor_intervals(&words, &off).is_empty());
    }

    #[test]
    fn censor_filter_graphs() {
        let none = censor_filters(&[], "bleep", 10.0, "a", "b");
        assert_eq!(none, vec!["[a]anull[b]".to_string()]);
        let mute = censor_filters(&[(1.0, 2.0)], "mute", 10.0, "a", "b");
        assert_eq!(mute, vec!["[a]asetnsamples=n=480:p=0,volume=volume=0:enable='between(t,1.000,2.000)'[b]".to_string()]);
        let bleep = censor_filters(&[(1.0, 2.0), (3.0, 3.5)], "bleep", 10.0, "a", "b");
        assert_eq!(bleep.len(), 3);
        assert!(bleep[1].starts_with("sine=frequency=1000"));
        assert!(bleep[1].contains("not(between(t,1.000,2.000)+between(t,3.000,3.500))"));
        assert!(bleep[2].ends_with("[b]"));
    }

    #[test]
    fn maps_words_through_cuts_and_speed() {
        let words = vec![w(0.5, 1.0, "drop-me"), w(2.0, 2.5, "a"), w(3.0, 3.5, "b"), w(10.0, 10.4, "c"), w(11.9, 12.4, "edge")];
        let segs = vec![
            Segment { src_start: 2.0, src_end: 4.0, speed: 1.0 },
            Segment { src_start: 10.0, src_end: 12.0, speed: 2.0 },
        ];
        let out = map_words_to_timeline(&words, &segs);
        let texts: Vec<&str> = out.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["a", "b", "c"], "words outside cuts or mostly cut away are dropped");
        assert!((out[2].start - 2.0).abs() < 1e-9, "second segment starts at output 2.0s");
        assert!((out[2].end - 2.2).abs() < 1e-9, "2x speed halves duration");
    }

    #[test]
    fn chunking_respects_size_gaps_and_sentences() {
        let words = vec![w(0.0, 0.2, "one"), w(0.2, 0.4, "two"), w(0.4, 0.6, "three"), w(0.6, 0.8, "four."), w(0.8, 1.0, "five"), w(3.0, 3.2, "six")];
        let chunks = chunk_words(&words, 3, 0.65);
        let sizes: Vec<usize> = chunks.iter().map(|c| c.len()).collect();
        assert_eq!(sizes, vec![3, 1, 1, 1]);
    }

    #[test]
    fn ass_output_styles() {
        let words = vec![w(0.0, 0.4, "hello"), w(0.4, 0.8, "fuck"), w(0.8, 1.2, "world")];
        let hl = build_ass(&words, &CaptionStyle::default());
        assert!(hl.contains("PlayResX: 1080") && hl.contains("PlayResY: 1920"));
        assert!(hl.contains("\\pos(540,1320)"));
        assert!(hl.contains("F***"), "censored + uppercase");
        assert!(!hl.to_lowercase().contains("fuck"));
        assert_eq!(hl.matches("Dialogue:").count(), 3, "highlight = one event per word");
        assert!(hl.contains("\\c&H0000E6FF"));

        let kara = build_ass(&words, &CaptionStyle { mode: "karaoke".into(), uppercase: false, ..CaptionStyle::default() });
        assert_eq!(kara.matches("Dialogue:").count(), 1);
        assert!(kara.contains("{\\kf40}hello"));

        let white = build_ass(&words, &CaptionStyle { mode: "pure_white".into(), censor: false, ..CaptionStyle::default() });
        assert!(white.contains("HELLO FUCK WORLD"));
    }

    #[test]
    fn looks_draw_the_layers_they_ask_for() {
        let words = vec![w(0.0, 0.4, "he"), w(0.4, 0.8, "got"), w(0.8, 1.2, "900")];
        let of = |v: Value| build_ass(&words, &CaptionStyle::from_value(&v));
        let lines = |a: &str| a.matches("Dialogue:").count();

        let boxed = of(json!({"boxed": "word"}));
        assert_eq!(lines(&boxed), 6, "a box and the text for each word");
        assert!(boxed.contains("Style: Box,") && boxed.contains("Dialogue: 0,") && boxed.contains("Dialogue: 1,"));

        let all = of(json!({"boxed": "line", "glow": 12, "split": 5, "style": "white"}));
        assert_eq!(lines(&all), 5, "box, glow, two ghosts, text");

        // Words still to come are there but invisible, so nothing jumps sideways as they appear.
        let build = of(json!({"style": "build"}));
        assert_eq!(lines(&build), 3);
        assert!(build.lines().filter(|l| l.starts_with("Dialogue")).all(|l| l.contains("HE") && l.contains("900")));
        assert_eq!(build.matches("\\alpha&HFF&").count(), 3);

        // Numbers stand out when asked.
        assert!(of(json!({"style": "white", "keywords": true, "highlight_color": "#112233"})).contains("{\\c&H00332211}900"));
        assert!(!of(json!({"style": "white", "highlight_color": "#112233"})).contains("&H00332211}900"));
        // One colour per caption, in turn.
        let pal = of(json!({"words_per_chunk": 1, "palette": ["#FF0000", "nonsense", "#00FF00"]}));
        assert!(pal.contains("&H000000FF}HE") && pal.contains("&H0000FF00}GOT") && pal.contains("&H000000FF}900"));
        for m in ["rise", "slam", "bounce", "shake"] {
            assert_ne!(of(json!({"motion": m})), of(json!({})), "{m} does something");
        }
        assert_eq!(of(json!({"motion": "explode", "boxed": "circle"})), of(json!({})), "unknown values are ignored");
    }

    #[test]
    fn a_look_cannot_smuggle_commands_into_the_subtitle_file() {
        let st = CaptionStyle::from_value(&json!({"font": "Evil,99,&H{\\pos(0,0)}\nDialogue: 0", "tilt": 900, "glow": -4, "look": "../x", "color": "}{\\fs900"}));
        assert!(!st.font.contains([',', '{', '}', '\\', '\n']));
        assert_eq!((st.tilt, st.glow, st.look.as_str()), (15.0, 0.0, "x"));
        let ass = build_ass(&[w(0.0, 0.4, "hi")], &st);
        assert_eq!(ass.lines().filter(|l| l.starts_with("Dialogue:")).count(), 1);
        assert!(!ass.contains("fs900"));
    }

    #[test]
    fn a_style_survives_being_saved_and_read_back() {
        let st = CaptionStyle::from_value(&json!({"enabled": true, "style": "karaoke", "boxed": "line", "palette": ["#ABCDEF"], "motion": "slam", "tilt": 3.5, "keywords": true}));
        let v = serde_json::to_value(&st).unwrap();
        assert_eq!(CaptionStyle::from_value(&v), st);
        for k in LOOK_KEYS {
            assert!(!v[*k].is_null(), "{k} is saved");
        }
    }

    #[test]
    fn style_from_profile_value() {
        let st = CaptionStyle::from_value(&json!({"enabled": true, "style": "white", "words_per_chunk": 9, "safe_y_px": 5000, "censor_mode": "MUTE", "profanity_extra": ["Heck"]}));
        assert!(st.enabled);
        assert_eq!(st.mode, "pure_white");
        assert_eq!(st.words_per_chunk, 6);
        assert_eq!(st.safe_y_px, 1760);
        assert_eq!(st.censor_mode, "mute");
        assert_eq!(st.profanity_extra, vec!["heck".to_string()]);
    }

    #[test]
    fn parses_stt_payloads() {
        let oa = parse_openai_transcription(&json!({"text": "hi there", "language": "en", "words": [{"word": " hi", "start": 0.0, "end": 0.3}, {"word": "there", "start": 0.3, "end": 0.7}]}));
        assert_eq!(oa.words.len(), 2);
        assert_eq!(oa.words[0].text, "hi");
        let segs = parse_openai_transcription(&json!({"segments": [{"start": 0.0, "end": 1.0, "text": "a bb"}]}));
        assert_eq!(segs.words.len(), 2);
        assert!((segs.words[1].start - 1.0 / 3.0).abs() < 1e-9);
        let wc = parse_whisper_cpp_json(&json!({"result": {"language": "en"}, "transcription": [
            {"offsets": {"from": 0, "to": 320}, "text": " Hello"},
            {"offsets": {"from": 320, "to": 500}, "text": " [BLANK_AUDIO]"},
            {"offsets": {"from": 500, "to": 900}, "text": " world"}
        ]}));
        assert_eq!(wc.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), vec!["Hello", "world"]);
        assert_eq!(wc.words[1].start, 0.5);
    }

    #[test]
    fn srt_is_censored() {
        let srt = build_srt(&[w(0.0, 0.5, "oh"), w(0.5, 1.0, "shit")], &CaptionStyle::default());
        assert!(srt.starts_with("1\n00:00:00,000 --> 00:00:01,000\noh s***"));
    }

    #[test]
    fn pieces_join_without_losing_or_doubling_a_word() {
        let w = |t: &str, s: f64, e: f64| Word { start: s, end: e, text: t.into() };
        let mut all = Vec::new();
        join_piece(&mut all, vec![w("one", 598.0, 598.4), w("seam", 599.6, 600.1), w("late", 601.0, 601.5)], 0.0, 600.0);
        // The next piece heard "seam" a touch later, on its own side of the line.
        join_piece(&mut all, vec![w("one", 598.0, 598.4), w("Seam", 599.75, 600.3), w("late", 601.0, 601.5)], 600.0, f64::MAX);
        assert_eq!(all.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["one", "seam", "late"]);
        let j = whole_words(vec![w("five", 0.0, 0.3), w("-star", 0.3, 0.6), w("- no", 1.0, 1.2), w("-", 1.3, 1.4), w("’cause", 3.0, 3.4)]);
        assert_eq!(j.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["five-star", "- no", "-", "’cause"]);
    }
}
