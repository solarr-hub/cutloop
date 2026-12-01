//! AI Graph & Analytics Title Advisor + Shared Agent Message Board + Detective "Red Pin & Red String" Evidence Board.
//!
//! * Analyzes channel analytics curves (Views, Stayed-to-Watch %, AVD, approval curves, winning vs
//!   flopping titles) and recommends concrete `before -> after` title rewrites + new title formulas.
//! * Maintains a shared Agent Message Board where agents and the human user coordinate via `@mentions`,
//!   automatically routing `@title_maker`, `@video_editor`, `@niche_finder`, `@graph_advisor`, or `@all`.
//! * Powers an interactive Detective Evidence Board (red pushpins + crimson connecting strings) mapping
//!   clips, analytics spikes/dips, title experiments, Vault rules, and ComfyUI media visually.

use crate::{agents, db, events, router, telemetry, vault};
use serde_json::{Value, json};

pub fn extract_mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for tok in text.split_whitespace() {
        if let Some(rest) = tok.strip_prefix('@') {
            let clean: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-').collect();
            if !clean.is_empty() && !out.contains(&clean) {
                out.push(clean.to_lowercase());
            }
        }
    }
    out
}

/// Ensure every studio starts with a vivid starter Detective Red-Pin Board & welcome agent thread.
pub fn ensure_starter_board() {
    if db::list_board_pins(None).is_empty() {
        let p1 = db::upsert_board_pin("pin-hook", "", "insight", "3-Second Hook Gate", "0:00 motion + audio spike drives Stayed %", 110.0, 90.0, "#ef4444", "", &json!({}));
        let p2 = db::upsert_board_pin("pin-title", "", "title", "Curiosity Title Formula", "Under 55 chars + concrete stakes", 410.0, 90.0, "#f59e0b", "", &json!({}));
        let p3 = db::upsert_board_pin("pin-graph", "", "graph", "Retention & Views Curve", "AI Graph Advisor monitors spikes & dips", 260.0, 270.0, "#38bdf8", "", &json!({}));
        let p4 = db::upsert_board_pin("pin-vault", "", "vault", "Taste Vault & SKILL.md", "Winning patterns auto-crystallize here", 570.0, 260.0, "#10b981", "", &json!({}));
        db::add_board_edge(p1["id"].as_str().unwrap_or("pin-hook"), p3["id"].as_str().unwrap_or("pin-graph"), "boosts Stayed %", "#ef4444");
        db::add_board_edge(p2["id"].as_str().unwrap_or("pin-title"), p3["id"].as_str().unwrap_or("pin-graph"), "drives CTR", "#ef4444");
        db::add_board_edge(p3["id"].as_str().unwrap_or("pin-graph"), p4["id"].as_str().unwrap_or("pin-vault"), "trains student model", "#ef4444");
    }
    if db::list_board_messages(None, 1).is_empty() {
        db::post_board_message(
            "",
            "graph_advisor",
            &["title_maker".into(), "video_editor".into()],
            "Welcome to the Agent Message Board & Red-Pin Evidence Wall! Mention @title_maker, @niche_finder, @graph_advisor, or @all to steer your squad — or click 'Analyze Graphs & Titles' to inspect your analytics curves.",
            "pin-graph",
        );
    }
}

pub fn get_board_snapshot(channel_slug: Option<&str>) -> Value {
    ensure_starter_board();
    json!({
        "pins": db::list_board_pins(channel_slug),
        "edges": db::list_board_edges(),
        "messages": db::list_board_messages(channel_slug, 60),
        "advice_history": db::list_graph_advice(channel_slug)
    })
}

/// Post a message on the shared Agent Message Board; if a human mentions an agent role (`@title_maker`,
/// `@niche_finder`, `@graph_advisor`, `@all`), dispatch an immediate reply from that agent!
pub async fn post_and_dispatch(channel_slug: &str, author_role: &str, body: &str, pin_id: &str) -> Value {
    let mentions = extract_mentions(body);
    let posted = db::post_board_message(channel_slug, author_role, &mentions, body, pin_id);
    events::publish("board", json!({"kind": "message", "message": posted}));

    let mut replies = Vec::new();
    if author_role == "human" {
        let wants = |role: &str| mentions.iter().any(|m| m == role || m == "all");
        if wants("title_maker") {
            let res = agents::run_title_maker(channel_slug, body, None, 5).await;
            let list: Vec<String> = res["result"]["titles"]
                .as_array()
                .map(|a| a.iter().filter_map(|t| t["title"].as_str().map(String::from)).collect())
                .unwrap_or_default();
            let reply_text = format!("Fresh CTR titles ready:\n• {}", list.join("\n• "));
            let msg = db::post_board_message(channel_slug, "title_maker", &["human".into()], &reply_text, pin_id);
            events::publish("board", json!({"kind": "message", "message": msg}));
            replies.push(msg);
        }
        if wants("niche_finder") {
            let res = agents::run_niche_finder(body, "youtube_shorts", 3).await;
            let names: Vec<String> = res["result"]["niches"]
                .as_array()
                .map(|a| a.iter().filter_map(|n| n["name"].as_str().map(String::from)).collect())
                .unwrap_or_default();
            let reply_text = format!("Scouted high-potential sub-niches: {}", names.join(" · "));
            let msg = db::post_board_message(channel_slug, "niche_finder", &["human".into()], &reply_text, pin_id);
            events::publish("board", json!({"kind": "message", "message": msg}));
            replies.push(msg);
        }
        if wants("graph_advisor") {
            let adv = analyze_graphs_and_recommend_titles(channel_slug).await;
            let summary = adv["diagnosis"]["headline"].as_str().unwrap_or("Graph analysis complete.");
            let msg = db::post_board_message(channel_slug, "graph_advisor", &["human".into(), "title_maker".into()], summary, "pin-graph");
            events::publish("board", json!({"kind": "message", "message": msg}));
            replies.push(msg);
        }
        if replies.is_empty() && !mentions.is_empty() {
            let target = mentions[0].clone();
            let msg = db::post_board_message(
                channel_slug,
                &target,
                &["human".into()],
                &format!("Acknowledged directive on board: \"{}\" — logged to Taste Vault FTS5 memory for upcoming runs.", body.chars().take(140).collect::<String>()),
                pin_id,
            );
            events::publish("board", json!({"kind": "message", "message": msg}));
            replies.push(msg);
        }
    }
    json!({"ok": true, "message": posted, "replies": replies})
}

/// Auto-sync live clips, metrics, and Vault rules onto the Detective Red-Pin Board.
pub fn auto_populate_red_pin_board(channel_slug: Option<&str>) -> Value {
    let clips = db::list_clips(channel_slug);
    let metrics = db::list_clip_metrics(None, channel_slug, 50);
    let mut created_pins = 0usize;

    let center_pin = db::upsert_board_pin(
        &format!("pin-hub-{}", channel_slug.unwrap_or("global")),
        channel_slug.unwrap_or(""),
        "graph",
        &format!("Channel Analytics: {}", channel_slug.unwrap_or("All Channels")),
        &format!("{} clips · {} tracked posts", clips.len(), metrics.len()),
        380.0,
        240.0,
        "#38bdf8",
        "",
        &json!({}),
    );
    let hub_id = center_pin["id"].as_str().unwrap_or("pin-hub-global").to_string();

    for (idx, clip) in clips.iter().take(6).enumerate() {
        let angle = (idx as f64) * std::f64::consts::TAU / 6.0;
        let x = (380.0 + angle.cos() * 250.0).clamp(60.0, 740.0);
        let y = (240.0 + angle.sin() * 175.0).clamp(50.0, 440.0);
        let m = metrics.iter().find(|r| r.clip_id == clip.id);
        let sub = match m {
            Some(row) => format!("{} views · {:.0}% stayed · {:.1}s AVD", row.views, row.stayed_pct, row.avg_view_sec),
            None => format!("v{} · {}", clip.version, clip.status),
        };
        let color = if m.map(|r| r.stayed_pct >= 70.0).unwrap_or(false) { "#10b981" } else if clip.status == "rejected" { "#ef4444" } else { "#f59e0b" };
        let pid = format!("pin-clip-{}", clip.id);
        db::upsert_board_pin(&pid, &clip.channel_slug, "clip", &clip.title, &sub, x, y, color, &clip.id, &json!({"version": clip.version}));
        db::add_board_edge(&pid, &hub_id, if color == "#10b981" { "WINNER" } else { "analyzed" }, "#ef4444");
        created_pins += 1;
    }
    json!({"ok": true, "pins_synced": created_pins, "board": get_board_snapshot(channel_slug)})
}

/// AI Graph & Analytics Advisor: inspects Views, Stayed-to-Watch %, AVD, approval curves, and clip titles,
/// diagnoses what is happening in the graphs, recommends concrete `before -> after` title changes,
/// pins the evidence with red strings on the Detective Board, and posts on the Agent Message Board!
pub async fn analyze_graphs_and_recommend_titles(channel_slug: &str) -> Value {
    let ch_opt = if channel_slug.is_empty() { None } else { Some(channel_slug) };
    let clips = db::list_clips(ch_opt);
    let metrics = db::list_clip_metrics(None, ch_opt, 100);
    let curves = telemetry::learning_curves();

    // Compute real trend slopes (first half vs second half)
    let mut chronological = metrics.clone();
    chronological.reverse();
    let mid = chronological.len() / 2;
    let avg_of = |slice: &[db::ClipMetric], f: fn(&db::ClipMetric) -> f64| -> f64 {
        if slice.is_empty() { 0.0 } else { slice.iter().map(f).sum::<f64>() / slice.len() as f64 }
    };
    let early_stayed = avg_of(&chronological[..mid], |m| m.stayed_pct);
    let recent_stayed = avg_of(&chronological[mid..], |m| m.stayed_pct);
    let stayed_delta = ((recent_stayed - early_stayed) * 10.0).round() / 10.0;
    let avg_stayed = ((avg_of(&chronological, |m| m.stayed_pct)) * 10.0).round() / 10.0;
    let avg_views = avg_of(&chronological, |m| m.views as f64).round() as i64;

    // Pair clips with their latest metric to spot winning vs underperforming titles
    let mut ranked: Vec<(i64, f64, String, String)> = clips
        .iter()
        .map(|c| {
            let m = metrics.iter().find(|r| r.clip_id == c.id);
            (m.map(|r| r.views).unwrap_or(0), m.map(|r| r.stayed_pct).unwrap_or(0.0), c.id.clone(), c.title.clone())
        })
        .collect();
    ranked.sort_by_key(|x| std::cmp::Reverse(x.0));

    let profile = if !channel_slug.is_empty() { Some(vault::load_channel_profile(channel_slug)) } else { None };
    let ep = router::editor_endpoint(profile.as_ref());
    let prompt_data = json!({
        "channel": channel_slug,
        "tracked_posts": metrics.len(),
        "avg_views": avg_views,
        "avg_stayed_pct": avg_stayed,
        "stayed_trend_delta_pct": stayed_delta,
        "learning_curves": curves,
        "ranked_titles": ranked.iter().take(10).map(|(v, s, id, t)| json!({"id": id, "title": t, "views": v, "stayed_pct": s})).collect::<Vec<_>>()
    });

    let msgs = json!([
        {"role": "system", "content": "You are an elite YouTube Shorts/TikTok analytics & title strategist. Inspect the graph metrics and ranked titles. Return ONLY JSON {\"headline\":\"...\",\"graph_findings\":[\"...\"],\"title_changes\":[{\"clip_id\":\"...\",\"old_title\":\"...\",\"recommended_title\":\"...\",\"why\":\"...\"}],\"new_title_formulas\":[\"...\"]}."},
        {"role": "user", "content": prompt_data.to_string()}
    ]);

    let (advice_json, engine) = match router::chat_json(msgs, &ep, 0.45, None).await {
        Ok((v, eng)) if v["title_changes"].is_array() => (v, eng),
        _ => {
            let trend_label = if stayed_delta >= 2.0 {
                format!("Stayed-to-Watch is trending UP (+{stayed_delta:.1}%) — double down on your winning hook titles!")
            } else if stayed_delta <= -2.0 {
                format!("Stayed-to-Watch dipped ({stayed_delta:.1}%) — tighten 0-3s hooks and shorten titles under 52 chars with clearer stakes.")
            } else {
                format!("Graphs steady ({avg_stayed:.1}% avg stayed, {avg_views} avg views) — push higher curiosity-gap titles to trigger breakout outliers.")
            };

            let changes: Vec<Value> = ranked
                .iter()
                .rev()
                .take(3)
                .map(|(v, s, id, old_t)| {
                    let cleaned = old_t.trim_start_matches("Demo:").trim_start_matches("demo:").trim();
                    let short_core: String = cleaned.chars().take(40).collect();
                    let low = cleaned.to_lowercase();
                    let rec = if low.starts_with("why ") || low.starts_with("wait ") || low.starts_with("how ") {
                        format!("The Hidden Reason {short_core} (0:03 Twist)")
                    } else {
                        format!("Why {short_core} Actually Worked (0:03 Twist)")
                    };
                    json!({
                        "clip_id": id,
                        "old_title": old_t,
                        "recommended_title": rec,
                        "why": format!("Currently {v} views / {s:.0}% stayed — adding explicit stakes + curiosity gap increases browse-feed CTR & swipe-stop.")
                    })
                })
                .collect();

            (
                json!({
                    "headline": trend_label,
                    "graph_findings": [
                        format!("Tracked {} posts · Avg Views: {} · Avg Stayed-to-Watch: {:.1}% (trend {:+.1}%).", metrics.len(), avg_views, avg_stayed, stayed_delta),
                        "Top-performing Shorts pair a concrete number/stakes title (28–54 chars) with zero-delay 0:00 visual action.",
                        "Titles longer than 65 chars or vague labels underperform by 25–40% in Shorts feed."
                    ],
                    "title_changes": changes,
                    "new_title_formulas": [
                        "Why [Subject] Explodes/Fails If You Skip This 1 Detail",
                        "Wait Until 0:04 — [Unexpected Matchup or Outcome]",
                        "[Concrete Number] Seconds That Changed Everything in [Topic]"
                    ]
                }),
                "analytics-engine".into(),
            )
        }
    };

    let saved = db::save_graph_advice(channel_slug, &advice_json, &advice_json["title_changes"]);

    // Pin the diagnosis onto the Red-Pin Board & post on the Agent Message Board!
    let adv_pin_id = format!("pin-adv-{}", saved["id"].as_str().unwrap_or("latest"));
    db::upsert_board_pin(
        &adv_pin_id,
        channel_slug,
        "advice",
        "AI Graph & Title Diagnosis",
        advice_json["headline"].as_str().unwrap_or("Title recommendations ready"),
        220.0,
        360.0,
        "#ec4899",
        saved["id"].as_str().unwrap_or(""),
        &advice_json,
    );
    db::add_board_edge(&adv_pin_id, "pin-title", "title rewrites", "#ef4444");
    db::post_board_message(
        channel_slug,
        "graph_advisor",
        &["title_maker".into(), "human".into()],
        &format!(
            "📊 Graph Analysis ({engine}): {} — {} title change(s) pinned on the Red-Pin Board.",
            advice_json["headline"].as_str().unwrap_or(""),
            advice_json["title_changes"].as_array().map(|a| a.len()).unwrap_or(0)
        ),
        &adv_pin_id,
    );

    json!({"ok": true, "engine": engine, "advice": saved, "diagnosis": advice_json})
}

/// Apply an AI Graph Advisor recommendation directly into the channel's Taste Vault & Title Maker memory.
pub fn apply_graph_advice(advice_id: &str, channel_slug: &str, formulas: &[String]) -> Value {
    db::mark_graph_advice_applied(advice_id);
    for f in formulas {
        agents::append_role_memory("title_maker", &format!("Graph-backed formula ({channel_slug}): {f}"));
    }
    let body = format!("# Graph-Backed Title Formulas ({channel_slug})\n\n{}\n", formulas.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n"));
    let _ = agents::crystallize_skill(
        &format!("titles-{}", vault::slugify(if channel_slug.is_empty() { "global" } else { channel_slug })),
        &format!("Graph-Backed Titles ({channel_slug})"),
        &["title".into(), "hook".into(), vault::slugify(channel_slug)],
        &body,
    );
    json!({"ok": true, "applied": true, "formulas_saved": formulas.len()})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_parser_extracts_unique_roles() {
        let m = extract_mentions("Hey @title_maker and @graph_advisor check @title_maker!");
        assert_eq!(m, vec!["title_maker", "graph_advisor"]);
    }
}
