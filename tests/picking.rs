//! Which moments get picked and where they're cut, on made-up streams whose good parts are known.

mod common;

use cutloop::bench::{self, Cut, Key, Score};
use cutloop::captions::Word;
use cutloop::crowd::{self, Moment};
use cutloop::harvester::{self, Candidate, SavedScan, Signals, WindowOpts, build_candidates, liveliness, moving_avg};
use cutloop::router::Endpoint;
use cutloop::taste::{Judgement, TasteModel, same_moment};
use cutloop::{db, judge};
use serde_json::{Value, json};
use std::time::Duration;

/// What the clip wall asks for.
const WALL: WindowOpts = WindowOpts { min_len: 15.0, max_len: 60.0, top_k: 10 };

/// Even numbers 0..1 that are the same on every run.
struct Dice(u64);
impl Dice {
    fn roll(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as f64 / (1u64 << 31) as f64
    }
}

/// Talking that rises and falls, in decibels per second, with parts of it 9 dB louder.
fn talking(secs: usize, seed: u64, bursts: &[(usize, usize)]) -> Signals {
    let mut d = Dice(seed * 7919 + 1);
    let _ = (0..20).map(|_| d.roll()).sum::<f64>();
    let mut s = Signals::new(secs as f64);
    let mut drift = 0.0;
    for t in 0..secs {
        drift = drift * 0.7 + (d.roll() - 0.5) * 6.0;
        let up = if bursts.iter().any(|(at, len)| (*at..at + len).contains(&t)) { 9.0 } else { 0.0 };
        s.loudness_db[t] = -28.0 + drift + up;
    }
    s
}

/// Ten bursts spread over three hours.
fn ten_bursts(seed: u64, len: usize) -> Vec<(usize, usize)> {
    let mut d = Dice(seed * 104_729 + 3);
    (0..10).map(|k| (400 + k * 1000 + (d.roll() * 600.0) as usize, len)).collect()
}

fn window(c: &Candidate) -> (f64, f64) {
    (c.start, c.end)
}

fn say(at: f64, text: &str) -> Vec<Word> {
    text.split(' ').enumerate().map(|(i, t)| Word { start: at + i as f64 * 0.35, end: at + i as f64 * 0.35 + 0.3, text: t.into() }).collect()
}

fn pick(start: f64, end: f64) -> Candidate {
    Candidate { index: 0, start, end, duration: end - start, score: 0.0, peak_t: start, reasons: vec![], snippet: String::new(), features: Default::default(), taste: 0.0, trim: (0.0, 0.0) }
}

#[test]
fn the_bench_adds_up() {
    // Worked out by hand. Viewers clipped 100-120 and 500-530 in a stream of 1,000 seconds.
    let clips: Vec<Moment> = [(100.0, 120.0), (500.0, 530.0)].iter().map(|(a, b)| Moment { start: *a, end: *b, views: 1, clips: 1, title: String::new() }).collect();
    let key = Key::Clips(clips.iter().map(|m| (m.start, m.end)).collect());
    // Shares 10 of 20 seconds with the first. Shares 9 of 30 with the second. Shares nothing.
    let picks = [pick(110.0, 140.0), pick(479.0, 509.0), pick(800.0, 820.0)];
    let s = bench::score(&picks, &key, 1000.0);
    assert_eq!((s.picks, s.hits, s.moments, s.found), (3, 1, 2, 1));
    // A 30 s window hits the first from 80 to 110 and the second from 485 to 515: 60 of 970 places.
    // A 20 s one hits from 90 to 110 and from 490 to 520: 50 of 980.
    assert!((s.random - (2.0 * 60.0 / 970.0 + 50.0 / 980.0)).abs() < 0.004, "{s:?}");
    assert!((s.precision() - 1.0 / 3.0).abs() < 1e-9 && (s.recall() - 0.5).abs() < 1e-9);
    let c = bench::cuts(&picks, &clips);
    assert_eq!(c, vec![Cut { late: 10.0, over: 20.0 }]);
    assert!(!c[0].whole() && Cut { late: -3.0, over: 0.0 }.whole() && !Cut { late: 0.0, over: -2.0 }.whole());

    // Streams that all score the same leave nothing to doubt. A mix does, and the middle is inside.
    let one = |hits: usize| Score { picks: 10, hits, ..Default::default() };
    assert_eq!(bench::range(&[one(2); 5]), Some((0.2, 0.2)));
    let mix: Vec<Score> = [0, 1, 1, 2, 6].iter().map(|h| one(*h)).collect();
    let (a, b) = bench::range(&mix).unwrap();
    assert!((0.05..0.15).contains(&a) && (0.3..0.45).contains(&b), "{a} {b}");
    assert_eq!(bench::range(&mix[..4]), None, "too few streams to say");
}

/// How many of the picks on a burst open after it began, and how many hold all of it.
fn held(len: usize) -> (usize, usize, usize) {
    let (mut on, mut late, mut whole) = (0, 0, 0);
    for seed in 0..12 {
        let bursts = ten_bursts(seed, len);
        for c in build_candidates(&talking(10_800, seed, &bursts), &[], WALL).0 {
            assert!(c.duration >= 14.9 && c.duration <= 60.1, "{c:?}");
            if let Some((at, end)) = bursts.iter().map(|(a, l)| (*a as f64, (a + l) as f64)).find(|(a, e)| c.start < *e && c.end > *a) {
                on += 1;
                late += (c.start > at) as usize;
                whole += (c.start <= at && c.end >= end) as usize;
            }
        }
    }
    (on, late, whole)
}

#[test]
fn a_moment_is_cut_whole() {
    // Three fixed lengths used to be tried, and the shortest won: a 40 second moment never fit.
    for len in [20, 40] {
        let (on, late, whole) = held(len);
        assert!(on >= 110, "{len} s: only {on} of 120 found");
        assert!(late * 20 <= on && whole * 10 >= on * 9, "{len} s: of {on} on a burst, {late} open late and {whole} hold it whole");
    }
    // Very short ones still get room before them.
    let (on, late, whole) = held(6);
    assert!(on > 60 && late == 0 && whole == on, "{on} {late} {whole}");
}

#[test]
fn whole_sentences_still_fit_the_longest_clip() {
    // Loud for a minute at a time, with lines of all lengths, so both ends have a line to reach for.
    let earlier = TasteModel { bad: 3, lead_sec: 5.0, ..Default::default() };
    for seed in 0..4 {
        let bursts = ten_bursts(seed, 60);
        let s = talking(10_800, seed, &bursts);
        let (mut d, mut at, mut words) = (Dice(seed + 9), 1.0, Vec::new());
        while at < 10_780.0 {
            let line = say(at, &format!("{}stop.", "word ".repeat(4 + (d.roll() * 8.0) as usize)));
            at = line.last().unwrap().end + 0.5 + d.roll() * 2.0;
            words.extend(line);
        }
        for taste in [&TasteModel::default(), &earlier] {
            let c = harvester::build_candidates_with(&s, &words, WALL, taste, &[]).0;
            assert_eq!(c.len(), 10);
            for c in &c {
                assert!((15.0..=60.0).contains(&c.duration) && (c.start..c.end).contains(&c.peak_t), "{c:?}");
                assert!(c.snippet.starts_with("word"), "opens on a line: {c:?}");
                assert!(words.iter().any(|w| w.text == "stop." && (-0.06..2.6).contains(&(c.end - w.end))), "ends in the pause after one: {c:?}");
            }
        }
    }
}

/// A stream in a hundred measured parts, watched most at the start and less and less after.
fn replayed_stream(secs: usize, seed: u64, bumps: &[(usize, f64)]) -> Signals {
    let mut s = talking(secs, seed, &[]);
    let part = secs as f64 / 100.0;
    let height = |i: usize| if i == 0 { 1.0 } else { 0.55 * (-(i as f64) / 40.0).exp() } + bumps.iter().find(|b| b.0 == i).map_or(0.0, |b| b.1);
    s.add_heatmap(&(0..100).map(|i| (i as f64 * part, (i + 1) as f64 * part, height(i))).collect::<Vec<_>>());
    s
}

#[test]
fn the_start_of_the_video_is_not_a_highlight() {
    // With real bumps, with none, and with one that is hard to see.
    for bumps in [&[(28, 0.7), (52, 0.3), (80, 0.2)][..], &[], &[(40, 0.1)]] {
        for seed in 0..6 {
            let c = build_candidates(&replayed_stream(7200, seed, bumps), &[], WALL).0;
            let ahead = c.iter().take(bumps.len()).all(|c| c.reasons[0].contains("replay"));
            assert!(ahead && c[0].start >= 72.0, "{bumps:?} {seed}: {:?}", c[0]);
            // The measurement taste learns from says replayed, not early.
            assert!(c.iter().all(|c| (c.features["replay"] > 0.0) == c.reasons[0].contains("replay")), "{c:?}");
        }
    }
}

#[test]
fn one_replayed_part_gives_one_card() {
    // Five hours: each part is three minutes long, room for several cards.
    for seed in 0..6 {
        let mut s = replayed_stream(18_000, seed, &[(28, 0.7), (52, 0.5), (80, 0.4)]);
        // Lively all through: shouting at both ends of each part, two minutes from each other.
        for part in [28, 52, 80] {
            for at in [part * 180 + 15, part * 180 + 135] {
                s.loudness_db[at..at + 20].iter_mut().for_each(|v| *v += 12.0);
            }
        }
        let c = build_candidates(&s, &[], WALL).0;
        assert_eq!(c.len(), 10, "guesses fill what's left");
        for part in [28.0, 52.0, 80.0] {
            let inside = c.iter().filter(|c| (part * 180.0..(part + 1.0) * 180.0).contains(&((c.start + c.end) / 2.0))).count();
            assert_eq!(inside, 1, "{seed}: part {part} in {:?}", c.iter().map(window).collect::<Vec<_>>());
        }
        assert_eq!(c.iter().filter(|c| c.reasons[0].contains("replay")).count(), 3);
        assert_eq!(c.iter().filter(|c| c.reasons[0].starts_with("My guess")).count(), 7);
    }
}

#[test]
fn a_few_long_clips_leave_room_for_guesses() {
    // Too few to fill the wall, and each one flat on top for a whole minute.
    let mut s = talking(10_800, 1, &ten_bursts(1, 8));
    s.crowd = (0..5).map(|k| Moment { start: 100.0 + k as f64 * 2000.0, end: 160.0 + k as f64 * 2000.0, views: 5, clips: 1, title: String::new() }).collect();
    let c = build_candidates(&s, &[], WALL).0;
    let guesses = c.iter().filter(|c| c.reasons[0].starts_with("My guess")).count();
    assert_eq!((c.len(), guesses), (10, 5));
}

#[test]
fn a_moment_beside_a_muted_part_is_found() {
    let mut found = 0;
    for seed in 0..12 {
        let bursts = ten_bursts(seed, 8);
        let mut s = talking(10_800, seed, &bursts);
        // Four muted parts of six minutes, each starting a minute after a burst.
        let muted = [1, 3, 5, 7].map(|k| bursts[k].0 + 68);
        for m in muted {
            s.loudness_db[m..m + 360].fill(-90.0);
        }
        let c = build_candidates(&s, &[], WALL).0;
        found += muted.iter().filter(|m| c.iter().any(|c| c.start <= (**m - 68) as f64 && c.end >= (**m - 60) as f64)).count();
        assert!(c.iter().all(|c| muted.iter().all(|m| c.end <= (*m + 10) as f64 || c.start >= (*m + 350) as f64)), "nothing is cut from the silence");
    }
    // Counting the silence in as well, 14.
    assert!(found >= 34, "{found} of 48");
    // Nothing but silence, and a minute of sound in the middle of nothing, are both fine.
    assert!(liveliness(&[-90.0; 3000]).iter().all(|v| *v == 0.0));
    let mut lone = vec![-90.0; 4000];
    lone[2000..2060].fill(-30.0);
    assert!(liveliness(&lone).iter().all(|v| v.is_finite()));
}

#[test]
fn a_stream_without_silence_is_measured_as_before() {
    // What it was, word for word, before muted parts were left out.
    let before = |db: &[f64]| -> Vec<f64> {
        let x: Vec<f64> = db.iter().map(|d| d.max(-60.0)).collect();
        let (mean, sq) = (moving_avg(&x, 600), moving_avg(&x.iter().map(|v| v * v).collect::<Vec<_>>(), 600));
        let z: Vec<f64> = (0..x.len()).map(|i| (x[i] - mean[i]) / (sq[i] - mean[i] * mean[i]).max(0.0).sqrt().max(1.5)).collect();
        let mut s: Vec<f64> = moving_avg(&z, 10).iter().zip(moving_avg(&z, 2)).map(|(w, n)| 0.85 * w + 0.15 * n).collect();
        s[..120].iter_mut().for_each(|v| *v *= 0.4);
        let top = s.iter().cloned().fold(0.0, f64::max).max(1e-9);
        s.iter().map(|v| (v / top).max(0.0)).collect()
    };
    let mut db = talking(7200, 4, &ten_bursts(4, 12)[..6]).loudness_db;
    // Very quiet is not silent.
    db[3000..3100].fill(-70.0);
    assert_eq!(liveliness(&db), before(&db));
    db[5000..5400].fill(-90.0);
    assert_ne!(liveliness(&db), before(&db));
}

#[test]
fn a_few_scene_changes_are_not_highlights() {
    for seed in 0..6 {
        let bursts = ten_bursts(seed, 8);
        let plain = talking(10_800, seed, &bursts);
        let mut s = plain.clone();
        // Twelve switches to a waiting screen, away from anything happening.
        s.add_scenes(&(0..12).map(|k| 150.0 + k as f64 * 850.0).collect::<Vec<_>>());
        let wins = |s: &Signals| build_candidates(s, &[], WALL).0.iter().map(window).collect::<Vec<_>>();
        assert_eq!(wins(&s), wins(&plain));
        // Still there for taste to learn from.
        s.scenes[bursts[0].0] = 4.0;
        assert!(build_candidates(&s, &[], WALL).0.iter().any(|c| c.features["cuts"] > 0.0));
    }
}

/// Somebody talks for ten minutes, gets loud from 265, loudest around 283, lands a punchline at
/// 296-300 and says nothing more until 310. `after` is how loud it is right after the punchline,
/// `room` is how loud it is whenever nobody talks.
fn punchline(after: f64, room: f64) -> (Signals, Vec<Word>) {
    let mut s = Signals::new(600.0);
    s.loudness_db = (0..600).map(|t| if (278..288).contains(&t) { -8.0 } else if (265..300).contains(&t) { -14.0 } else { room.max(if t % 10 < 6 { -30.0 } else { room }) }).collect();
    let mut words = Vec::new();
    for k in (0..60).filter(|k| *k != 29 && *k != 30) {
        words.extend(say(k as f64 * 10.0 + 0.2, "so I was walking down the street and then he left."));
    }
    words.extend(say(290.2, "and that is when I told him no way."));
    let mut last = say(296.25, "this was the punchline the whole time you know guys!");
    last.last_mut().unwrap().end = 299.9;
    words.extend(last);
    words.sort_by(|a, b| a.start.total_cmp(&b.start));
    s.loudness_db[300..305].fill(after);
    s.loudness_db[305..310].fill(room);
    (s, words)
}

#[test]
fn the_laugh_after_the_last_line_stays_in() {
    let end = |s: &Signals, w: &[Word], o: WindowOpts, t: &TasteModel| {
        let c = harvester::build_candidates_with(s, w, o, t, &[]).0;
        c.into_iter().find(|c| c.start < 296.0 && c.end > 299.0).expect("the punchline is offered")
    };
    let o = WindowOpts { min_len: 10.0, max_len: 35.0, top_k: 5 };
    let none = TasteModel::default();
    // Everyone laughs, about as loud as the line was.
    let (s, w) = punchline(-15.0, -50.0);
    let laugh = end(&s, &w, o, &none);
    assert!((303.0..=304.0).contains(&laugh.end), "{laugh:?}");
    assert!(laugh.duration <= 35.0, "{laugh:?}");
    // Not past the longest clip they asked for.
    let short = end(&s, &w, WindowOpts { max_len: laugh.duration - 2.0, ..o }, &none);
    assert!(short.end < laugh.end && short.duration <= laugh.duration - 1.9, "{short:?}");
    // It goes quiet: nothing to wait for.
    let (s2, w2) = punchline(-50.0, -50.0);
    assert!((end(&s2, &w2, o, &none).end - 300.25).abs() < 0.11, "{:?}", end(&s2, &w2, o, &none));
    // Game sound that is always there, about as loud as the line, is not a laugh.
    let (s3, w3) = punchline(-16.0, -16.0);
    assert!(end(&s3, &w3, o, &none).end < 300.4, "{:?}", end(&s3, &w3, o, &none));
    // Somebody who says endings drag gets the short one.
    let drags = TasteModel { bad: 1, tail_sec: -1.5, ..Default::default() };
    assert!(end(&s, &w, o, &drags).end < 300.4);
    // Viewers chose where their own clips end.
    let mut theirs = s.clone();
    theirs.crowd = vec![Moment { start: 288.0, end: 300.0, views: 9, clips: 1, title: String::new() }];
    let c = end(&theirs, &w, o, &none);
    assert!(c.reasons[0].contains("clipped") && c.end < 300.4, "{c:?}");
}

/// A scanned stream on disk, the way a scan leaves it.
fn scanned(ch: &str, signals: Signals, words: Vec<Word>) -> db::VodRecord {
    let v = harvester::create_vod(ch, "", "x.mp4", "Stream").unwrap();
    let p = cutloop::config::uploads_dir().join("vods").join(ch).join(format!("{}.scan.json", v.id));
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, serde_json::to_vec(&SavedScan { signals, words, min_len: 15.0, max_len: 60.0, top_k: 10 }).unwrap()).unwrap();
    v
}

#[test]
fn liking_all_ten_brings_ten_new_ones() {
    common::setup("picking", "");
    let bursts: Vec<(usize, usize)> = (0..30).map(|k| (400 + k * 340, 8)).collect();
    let vod = scanned("likes", talking(10_800, 2, &bursts), vec![]);
    let cards = |v: &db::VodRecord| -> Vec<Candidate> { serde_json::from_value(v.candidates.clone()).unwrap() };
    let first = cards(&harvester::rerank(&vod.id).unwrap());
    assert_eq!(first.len(), 10);
    let tap = |c: &Candidate, good: bool, why: &[&str]| {
        db::save_judgement(&Judgement { vod_id: vod.id.clone(), channel_slug: "likes".into(), start: c.start, end: c.end, good, reasons: why.iter().map(|r| r.to_string()).collect(), features: c.features.clone(), ..Default::default() }).unwrap()
    };
    first.iter().for_each(|c| tap(c, true, &[]));

    let mut seen = first.clone();
    let second = cards(&harvester::rerank(&vod.id).unwrap());
    let new: Vec<&Candidate> = second.iter().filter(|c| !first.iter().any(|f| window(f) == window(c))).collect();
    assert_eq!((new.len(), second.len()), (10, 20));
    assert!(new.iter().all(|n| first.iter().all(|f| !same_moment(window(n), window(f)))), "nothing they already have");
    for f in &first {
        let kept = second.iter().find(|c| window(c) == window(f)).expect("the liked ones stay");
        assert_eq!((kept.score, &kept.reasons, &kept.features), (f.score, &f.reasons, &f.features));
    }
    assert_eq!(second.iter().map(|c| c.index).collect::<Vec<_>>(), (0..20).collect::<Vec<_>>());

    // Rejected for the moment itself: gone. Rejected for its trimming: back again.
    tap(new[0], false, &["not_funny"]);
    tap(new[1], false, &["started_late"]);
    seen.extend(new[..1].iter().map(|c| (*c).clone()));
    let third = cards(&harvester::rerank(&vod.id).unwrap());
    let fresh: Vec<&Candidate> = third.iter().filter(|c| !first.iter().any(|f| window(f) == window(c))).collect();
    assert_eq!((fresh.len(), third.len()), (10, 20));
    assert!(fresh.iter().all(|n| seen.iter().all(|f| !same_moment(window(n), window(f)))));
    assert!(fresh.iter().any(|n| same_moment(window(n), window(new[1]))));
}

#[test]
fn the_ai_is_not_asked_about_guesses_nobody_will_see() {
    let bursts = ten_bursts(5, 8);
    let mut s = talking(10_800, 5, &bursts);
    let words: Vec<Word> = (0..1000).flat_map(|k| say(k as f64 * 10.0, "so I was walking down the street and then he left.")).collect();
    let read = |s: &Signals| harvester::worth_reading(s, &words, WALL, &TasteModel::default(), &[]);
    let clip = |k: usize| Moment { start: 300.0 + k as f64 * 1000.0, end: 330.0 + k as f64 * 1000.0, views: 5, clips: 1, title: String::new() };
    s.crowd = (0..5).map(clip).collect();
    let some = read(&s);
    assert!(some.len() > 10 && some.iter().all(|w| s.crowd.iter().all(|m| !same_moment(*w, (m.start, m.end)))), "{}", some.len());
    s.crowd = (0..6).map(clip).collect();
    assert!(read(&s).is_empty(), "six from viewers, so no guess is shown");
    s.crowd.clear();
    assert!(harvester::worth_reading(&s, &[], WALL, &TasteModel::default(), &[]).is_empty(), "nothing was said");
}

/// Stands in for Ollama. It answers each question the way `how` says, counting from 0.
async fn fake_ai(how: impl Fn(usize) -> Option<&'static str> + Clone + Send + Sync + 'static) -> (Endpoint, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use axum::{Json, Router, routing::post};
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    let app = Router::new().route("/api/chat", post(move |Json(_): Json<Value>| {
        let how = how(count.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
        async move {
            match how {
                Some(a) => Json(json!({"message": {"content": a}})),
                None => std::future::pending().await,
            }
        }
    }));
    let on = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ep = Endpoint { name: "ollama".into(), base_url: format!("http://{}", on.local_addr().unwrap()), api_key: String::new(), model: "m".into() };
    tokio::spawn(async move { axum::serve(on, app).await.unwrap() });
    (ep, asked)
}

#[tokio::test]
async fn a_slow_or_moody_ai_keeps_the_marks_it_made() {
    let words: Vec<Word> = (0..12).flat_map(|k| say(k as f64 * 100.0 + 1.0, "watch this jump oh no who put a cactus there my inventory")).collect();
    let wins: Vec<(f64, f64)> = (0..12).map(|k| (k as f64 * 100.0, k as f64 * 100.0 + 12.0)).collect();
    let ask = |ep: Endpoint, sec: f64| {
        let (words, wins) = (words.clone(), wins.clone());
        async move { judge::marks_within(Duration::from_secs_f64(sec), &ep, &words, &wins, &[], |_| ()).await }
    };
    // Five answers and then nothing more.
    let (ep, _) = fake_ai(|i| (i < 5).then_some("7")).await;
    let m = ask(ep, 3.0).await.unwrap();
    assert_eq!(m.iter().map(|m| m.start).collect::<Vec<_>>(), [0.0, 100.0, 200.0, 300.0, 400.0]);
    // Those five are enough to change the order.
    let mut s = talking(1200, 3, &[]);
    (0..12).for_each(|k| s.loudness_db[k * 100 + 2..k * 100 + 9].fill(-12.0 - k as f64 * 0.3));
    let order = |s: &Signals| build_candidates(s, &words, WindowOpts { min_len: 10.0, max_len: 20.0, top_k: 10 }).0.iter().map(window).collect::<Vec<_>>();
    let before = order(&s);
    s.marks = m.iter().enumerate().map(|(i, m)| judge::Mark { mark: i as f64, ..m.clone() }).collect();
    assert_ne!(order(&s), before);
    // Two before it stalls can't put anything in order.
    let (ep, _) = fake_ai(|i| (i < 2).then_some("7")).await;
    assert_eq!(ask(ep, 1.0).await.unwrap_err(), "it took too long");
    // One odd answer is skipped.
    let (ep, _) = fake_ai(|i| Some(if i == 4 { "Well," } else { "3" })).await;
    let m = ask(ep, 20.0).await.unwrap();
    assert!(m.len() == 11 && m.iter().all(|m| m.start != 400.0), "{m:?}");
    // Two in a row and it isn't asked again.
    let (ep, asked) = fake_ai(|i| Some(if i > 6 { "Well," } else { "3" })).await;
    assert_eq!(ask(ep, 20.0).await.unwrap().len(), 7);
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 9);
}

#[tokio::test]
async fn progress_is_read_to_the_end_whatever_the_bytes() {
    // What yt-dlp prints on Windows for somebody called Jose with an accent, then a long download.
    let mut said = b"[download] Destination: C:\\Users\\Jos\xe9\\o.mp4\r\n".to_vec();
    for i in 0..5000 {
        said.extend(format!("[download]  {:.1}% of 1.00GiB at 9.00MiB/s\r\n", i as f64 / 50.0).bytes());
    }
    said.extend(b"[download] 100% of 1.00GiB");
    // As small as a real pipe, so a reader that stops leaves the writer stuck.
    let (mut writer, reader) = tokio::io::duplex(4096);
    let wrote = tokio::spawn(async move { tokio::io::AsyncWriteExt::write_all(&mut writer, &said).await });
    let (mut lines, mut last) = (0, None);
    let read = harvester::each_line(reader, |l| {
        lines += 1;
        last = harvester::parse_ytdlp_progress(l).or(last);
    });
    tokio::time::timeout(Duration::from_secs(20), read).await.expect("reads to the end");
    wrote.await.unwrap().expect("the writer is never cut off");
    assert_eq!((lines, last), (5002, Some(100.0)));
}

#[tokio::test]
async fn a_gap_in_the_sound_does_not_move_what_comes_after() {
    if !common::ffmpeg_available() {
        eprintln!("ffmpeg missing; skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| dir.path().join(n).to_string_lossy().to_string();
    // Beeps at 2-3 and 16-17 seconds, and nothing at all stored from 5 to 13.
    let beeps = "volume='if(between(t,2,3)+between(t,16,17),1,0.001)':eval=frame,aselect='lt(t,5)+gte(t,13)'";
    common::ffmpeg(&["-f", "lavfi", "-i", "sine=frequency=500:sample_rate=16000:duration=20", "-af", beeps, "-c:a", "aac", &at("gap.mkv")]);
    let e = crowd::envelope(&dir.path().join("gap.mkv")).await.unwrap();
    let top = e.iter().cloned().fold(0.0, f32::max);
    let loud: Vec<f64> = e.iter().enumerate().filter(|(_, v)| **v > top * 0.8).map(|(i, _)| i as f64 / 40.0).collect();
    let second = loud.iter().find(|t| **t > 5.0).expect("the second beep");
    assert!((loud[0] - 2.0).abs() < 0.15 && (second - 16.0).abs() < 0.15, "{} {second}", loud[0]);
}
