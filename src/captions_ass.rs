//! Slice-Scoped Kinetic `.ass` Caption Generator & Multi-Slice Merger.
//!
//! Ensures that when up to 10 Clip-Swarm agents generate kinetic captions concurrently on
//! disjoint slices `[slice_start_ms..slice_end_ms]`, every event strictly inherits the Global
//! Director's `.ass` style preset, stays strictly within its assigned slice bounds (zero
//! mid-word splits or cross-slice timestamp overlaps), and merges cleanly in Stage 3.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssStylePreset {
    pub name: String,
    pub font_name: String,
    pub font_size: u32,
    pub primary_color: String,   // ASS &HAABBGGRR
    pub highlight_color: String, // ASS &HAABBGGRR
    pub outline_color: String,
    pub outline_px: f32,
    pub margin_v: u32,
    pub alignment: u8,
}

impl Default for AssStylePreset {
    fn default() -> Self {
        Self {
            name: "CutLoopKinetic".into(),
            font_name: "Montserrat ExtraBold".into(),
            font_size: 74,
            primary_color: "&H00FFFFFF".into(),
            highlight_color: "&H0000E5FF".into(),
            outline_color: "&H00000000".into(),
            outline_px: 4.0,
            margin_v: 440,
            alignment: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordToken {
    pub word: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssDialogueEvent {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub slice_index: usize,
}

pub fn format_ass_time(ms: u64) -> String {
    let cs_total = ms / 10;
    let cs = cs_total % 100;
    let sec_total = cs_total / 100;
    let sec = sec_total % 60;
    let min_total = sec_total / 60;
    let min = min_total % 60;
    let hr = min_total / 60;
    format!("{hr}:{min:02}:{sec:02}.{cs:02}")
}

/// Generate kinetic pop-in `.ass` dialogue events strictly clamped to `[slice_start_ms..slice_end_ms]`.
/// Context-overlap words outside the slice are read-only and never emitted here.
pub fn generate_slice_events(
    slice_index: usize,
    slice_start_ms: u64,
    slice_end_ms: u64,
    words: &[WordToken],
    style: &AssStylePreset,
    max_words_per_line: usize,
) -> Vec<AssDialogueEvent> {
    let owned: Vec<&WordToken> = words
        .iter()
        .filter(|w| w.start_ms >= slice_start_ms && w.start_ms < slice_end_ms && !w.word.trim().is_empty())
        .collect();
    let chunk_size = max_words_per_line.clamp(1, 6);
    let mut events = Vec::new();
    let mut prev_end = slice_start_ms;

    for chunk in owned.chunks(chunk_size) {
        let Some(first) = chunk.first() else { continue };
        let Some(last) = chunk.last() else { continue };
        let start_ms = first.start_ms.max(prev_end).max(slice_start_ms);
        let end_ms = last.end_ms.min(slice_end_ms).max(start_ms + 80).min(slice_end_ms);
        if end_ms <= start_ms {
            continue;
        }
        prev_end = end_ms;
        // Highlight the punchiest word in the chunk with kinetic pop scale + director highlight color
        let punch_idx = chunk
            .iter()
            .enumerate()
            .max_by_key(|(_, w)| w.word.len())
            .map(|(i, _)| i)
            .unwrap_or(0);
        let mut parts = Vec::with_capacity(chunk.len());
        for (i, w) in chunk.iter().enumerate() {
            let clean = w.word.trim().replace(['{', '}', '\r', '\n'], "");
            if i == punch_idx {
                parts.push(format!(
                    "{{\\c{}\\fscx112\\fscy112\\t(0,110,\\fscx100\\fscy100)}}{}{{\\c{}}}",
                    style.highlight_color, clean, style.primary_color
                ));
            } else {
                parts.push(clean);
            }
        }
        events.push(AssDialogueEvent {
            start_ms,
            end_ms,
            text: format!("{{\\fscx92\\fscy92\\t(0,80,\\fscx100\\fscy100)}}{}", parts.join(" ")),
            slice_index,
        });
    }
    events
}

/// Merge slice dialogue events chronologically into one unified `.ass` subtitle document.
/// Guarantees monotonic non-overlapping timestamps across slice seams.
pub fn merge_slice_ass(style: &AssStylePreset, all_slice_events: &[Vec<AssDialogueEvent>]) -> String {
    let mut flat: Vec<AssDialogueEvent> = all_slice_events.iter().flatten().cloned().collect();
    flat.sort_by_key(|e| (e.start_ms, e.slice_index));

    // Enforce strict non-overlap across seams
    for i in 1..flat.len() {
        let prev_end = flat[i - 1].end_ms;
        if flat[i].start_ms < prev_end {
            flat[i].start_ms = prev_end;
            if flat[i].end_ms <= flat[i].start_ms {
                flat[i].end_ms = flat[i].start_ms + 60;
            }
        }
    }

    let mut out = format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 1080\nPlayResY: 1920\nScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: {},{},{},{},&H0000FFFF,{},&H64000000,-1,0,0,0,100,100,0,0,1,{:.1},1,{},40,40,{},-1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        style.name,
        style.font_name,
        style.font_size,
        style.primary_color,
        style.outline_color,
        style.outline_px,
        style.alignment,
        style.margin_v
    );

    for ev in &flat {
        out.push_str(&format!(
            "Dialogue: 0,{},{},{},,0,0,0,,{}\n",
            format_ass_time(ev.start_ms),
            format_ass_time(ev.end_ms),
            style.name,
            ev.text
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_ass_clamps_strictly_and_merges_without_overlap() {
        let style = AssStylePreset::default();
        let words = vec![
            WordToken { word: "Context".into(), start_ms: 0, end_ms: 800 },
            WordToken { word: "Twin".into(), start_ms: 2000, end_ms: 2400 },
            WordToken { word: "Turbo".into(), start_ms: 2450, end_ms: 2900 },
            WordToken { word: "Next".into(), start_ms: 5000, end_ms: 5600 },
        ];
        let s0 = generate_slice_events(0, 2000, 5000, &words, &style, 3);
        let s1 = generate_slice_events(1, 5000, 8000, &words, &style, 3);
        assert_eq!(s0.len(), 1);
        assert_eq!(s1.len(), 1);
        assert!(s0[0].start_ms >= 2000 && s0[0].end_ms <= 5000);
        let merged = merge_slice_ass(&style, &[s0, s1]);
        assert!(merged.contains("CutLoopKinetic"));
        assert!(merged.contains("Twin"));
        assert!(merged.contains("Next"));
        assert!(!merged.contains("Context"));
    }
}
