//! Which moments get picked and where they're cut, on made-up streams whose good parts are known.

use cutloop::bench::{self, Cut, Key, Score};
use cutloop::crowd::Moment;
use cutloop::harvester::Candidate;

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
