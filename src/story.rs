//! Does a clip make sense to someone who never saw the stream?
//!
//! Works only from what was said: a clip should open on the start of a thought, close on a finished
//! one, and have something happen in between. Clips with little or no talking get no opinion at
//! all, because a great silent moment is still a great moment.

use crate::captions::{SENTENCE_ENDS, Word, normalize_token};

/// Question marks, also the wide and the Arabic one.
const ASKS: &[char] = &['?', '\u{ff1f}', '\u{61f}'];

/// One spoken line: the words `from..to` of the transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub from: usize,
    pub to: usize,
    pub start: f64,
    pub end: f64,
    /// How finished it sounds: 1 for a proper full stop, less for a bare pause, little for trailing off.
    pub closed: f64,
}

/// Openers that lean on a sentence the viewer never heard.
const LEANS: &[&str] = &["and", "but", "because", "cause", "cuz", "or", "which", "than", "also", "plus", "nor", "whereas", "except"];
/// Openers that point at something unseen. Common in speech, so only a small mark down.
const POINTS: &[&str] = &["he", "hes", "she", "shes", "they", "theyre", "it", "its", "that", "thats", "those", "these", "him", "her", "them", "so", "then", "yeah", "yes", "no", "nah"];
/// Nobody finishes a thought on one of these.
const HANGS: &[&str] = &["and", "but", "because", "cause", "or", "the", "a", "an", "to", "of", "my", "your", "his", "their", "our", "if", "when", "im", "were", "youre", "gonna", "with", "for", "is", "are", "was", "like", "so", "than", "which", "i"];
const FILLER: &[&str] = &["um", "uh", "er", "erm", "hmm", "mm", "okay", "ok", "alright", "well", "like"];

/// Under this many words, what was said doesn't decide anything.
const ENOUGH: usize = 10;
/// The mark a clip with no opinion gets, close to an ordinary talking clip.
pub const UNKNOWN: f64 = 0.8;

fn is(list: &[&str], w: &str) -> bool {
    list.contains(&w)
}

/// Split a transcript into spoken lines, at punctuation and at real pauses.
pub fn lines(words: &[Word]) -> Vec<Line> {
    let mut out = Vec::new();
    let mut from = 0;
    for (i, w) in words.iter().enumerate() {
        let t = w.text.trim_end().trim_end_matches(['"', '\'', '\u{201d}', ')']);
        let trails = t.ends_with("...") || t.ends_with('\u{2026}') || t.ends_with(['-', ',']);
        let stop = t.ends_with(SENTENCE_ENDS) && !trails;
        let gap = words.get(i + 1).map_or(f64::MAX, |n| n.start - w.end);
        // Some stretches come back with no punctuation at all: settle for smaller pauses there.
        if stop || trails && !t.ends_with(',') || gap > 0.8 || (i - from > 24 && gap > 0.3) {
            let cut = |list: &[&str], w: &Word| is(list, &normalize_token(&w.text));
            let hangs = trails || (!stop && (cut(HANGS, w) || cut(LEANS, &words[from])));
            out.push(Line { from, to: i + 1, start: words[from].start, end: w.end, closed: if hangs { 0.2 } else if stop { 1.0 } else { 0.7 } });
            from = i + 1;
        }
    }
    out
}

/// How well a line works as the first thing a stranger hears, 0..1.
pub fn opens(words: &[Word], l: &Line) -> f64 {
    let said: Vec<String> = words[l.from..l.to].iter().map(|w| normalize_token(&w.text)).filter(|w| !w.is_empty()).collect();
    let Some(first) = said.iter().find(|w| !is(FILLER, w)) else { return 0.4 };
    let asks = words[l.to - 1].text.trim_end().ends_with(ASKS);
    let mark: f64 = if is(LEANS, first) {
        0.2
    } else if is(POINTS, first) {
        0.6
    } else if said.len() < 3 {
        0.7
    } else {
        0.9
    };
    (mark + if asks && said.len() > 2 { 0.1 } else { 0.0 }).min(1.0)
}

/// Move a clip's edges to the start of one line and the end of another. Either side is `None`
/// when no spoken line is close enough.
pub fn edges(words: &[Word], ls: &[Line], start: f64, end: f64, duration: f64) -> (Option<f64>, Option<f64>) {
    let near = |t: f64| ls.partition_point(|l| l.end < t);
    let mid = (start + end) / 2.0;
    let a = ls[near(start - 6.0)..]
        .iter()
        .enumerate()
        .take_while(|(_, l)| l.start <= start + 2.0)
        .filter(|(_, l)| l.start >= start - 6.0 && l.start < mid)
        .map(|(i, l)| {
            let k = near(start - 6.0) + i;
            let before = if k == 0 { 0.0 } else { ls[k - 1].end };
            ((l.start - 0.15).max(before).max(0.0), opens(words, l) - 0.1 * (l.start - start).abs())
        })
        .max_by(|x, y| x.1.total_cmp(&y.1))
        .map(|x| x.0);
    let first = near(end - 2.5);
    let b = ls[first..]
        .iter()
        .enumerate()
        .take_while(|(_, l)| l.end <= end + 6.0)
        .filter(|(_, l)| l.end > mid)
        .map(|(i, l)| {
            let next = ls.get(first + i + 1).map_or(duration, |n| n.start);
            ((l.end + 0.35).min(next.max(l.end)), l.closed - 0.1 * (l.end - end).abs())
        })
        .max_by(|x, y| x.1.total_cmp(&y.1))
        .map(|x| x.0);
    (a, b)
}

/// How well `start..end` stands on its own, 0..1. `None` when there's too little talking to say.
pub fn stands_alone(words: &[Word], ls: &[Line], start: f64, end: f64) -> Option<f64> {
    let heard: Vec<&Line> = ls[ls.partition_point(|l| l.end <= start)..].iter().take_while(|l| l.start < end).collect();
    if heard.iter().map(|l| l.to - l.from).sum::<usize>() < ENOUGH {
        return None;
    }
    let (first, last) = (heard[0], heard[heard.len() - 1]);
    let open = if first.start < start - 0.3 { 0.0 } else { opens(words, first) };
    let close = if last.end > end + 0.3 { 0.0 } else { last.closed };
    // Something asked, or something exclaimed, with more said after it.
    let turn = heard[..heard.len() - 1].iter().any(|l| words[l.to - 1].text.trim_end().ends_with(|c| c == '!' || c == '\u{ff01}' || ASKS.contains(&c)));
    Some(0.45 * open + 0.4 * close + if turn { 0.15 } else { 0.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines separated by `|`, one second of silence between them.
    fn talk(text: &str) -> Vec<Word> {
        let (mut t, mut out) = (10.0, Vec::new());
        for line in text.split('|') {
            for w in line.split_whitespace() {
                out.push(Word { start: t, end: t + 0.25, text: w.into() });
                t += 0.3;
            }
            t += 1.0;
        }
        out
    }

    #[test]
    fn lines_end_at_punctuation_pauses_and_trailing_off() {
        let w = talk("How is a gold in here? No idea. | I was gonna | but I don't... Whatever, man.");
        let l = lines(&w);
        let say: Vec<String> = l.iter().map(|l| w[l.from..l.to].iter().map(|x| x.text.as_str()).collect::<Vec<_>>().join(" ")).collect();
        assert_eq!(say, ["How is a gold in here?", "No idea.", "I was gonna", "but I don't...", "Whatever, man."]);
        assert_eq!(l.iter().map(|l| l.closed).collect::<Vec<_>>(), [1.0, 1.0, 0.2, 0.2, 1.0]);
        assert!(lines(&[]).is_empty());
        // Japanese, Hindi and Arabic end their sentences too.
        let ends = lines(&talk("\u{306d}\u{ff1f} \u{306f}\u{3044}\u{3002} \u{939}\u{93e}\u{901}\u{964} \u{645}\u{627}\u{61f}"));
        assert_eq!(ends.iter().map(|l| l.closed).collect::<Vec<_>>(), [1.0; 4]);
    }

    #[test]
    fn a_whole_thought_beats_a_piece_of_one() {
        let w = talk("and that's why he never | How is a gold player in an emerald lobby? | I don't even understand. | because if you | look at the");
        let l = lines(&w);
        let whole = stands_alone(&w, &l, l[1].start - 0.1, l[2].end + 0.2).unwrap();
        let piece = stands_alone(&w, &l, l[0].start - 0.1, l[3].end + 0.1).unwrap();
        let mid = stands_alone(&w, &l, l[1].start + 1.0, l[4].end - 0.4).unwrap();
        assert!(whole > 0.9 && piece < 0.5 && mid < 0.2, "{whole} {piece} {mid}");
        assert_eq!(stands_alone(&w, &l, 500.0, 530.0), None, "nothing said, no opinion");
        assert_eq!(stands_alone(&[], &[], 0.0, 30.0), None);
    }

    #[test]
    fn edges_prefer_a_clean_opening_and_a_finished_ending() {
        let w = talk("How is a gold player in here? | and he just stood there doing nothing for a whole minute straight | so I lost the round | because of the");
        let l = lines(&w);
        // Asked to open on "and he just...", it backs up to the question instead.
        let (a, b) = edges(&w, &l, l[1].start - 0.2, l[3].end, 100.0);
        assert!((a.unwrap() - (l[0].start - 0.15)).abs() < 0.01, "{a:?}");
        assert!((b.unwrap() - (l[2].end + 0.35)).abs() < 0.01, "{b:?}");
        assert_eq!(edges(&w, &l, 60.0, 80.0, 100.0), (None, None));
        assert_eq!(edges(&[], &[], 60.0, 80.0, 100.0), (None, None));
    }
}
