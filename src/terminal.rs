//! CutLoop without a window: plain commands, and a full-screen view with `cutloop ui`.
//!
//! They use the same database, notes and rules as the web pages, so nothing here can disagree with
//! them, and the server doesn't have to be running.

use crate::{db, domain, library, remote, starter, stats, study, vault};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Padding, Paragraph, Wrap};
use ratatui::Frame;
use serde_json::Value;
use std::io::{BufRead, IsTerminal, Write};
use std::sync::mpsc;
use std::time::Duration;
use tokio::runtime::Runtime;

pub const COMMANDS: &[&str] = &["start", "status", "track", "study", "tell", "notes", "address", "ui"];

/// Run one of `COMMANDS`. `args` starts after the command's name.
pub fn run(rt: &Runtime, command: &str, args: &[String]) -> Result<(), String> {
    let rest = args.iter().filter(|a| !a.starts_with("--")).cloned().collect::<Vec<_>>().join(" ");
    let need = |what: &str| if rest.trim().is_empty() { Err(format!("Like this: cutloop {command} {what}")) } else { Ok(()) };
    match command {
        "start" => start(rt),
        "status" => {
            print!("{}", status(&stats::page(None)));
            Ok(())
        }
        "track" => {
            need("https://www.youtube.com/@yourchannel   (add --watch if it isn't yours)")?;
            println!("Reading the channel…");
            rt.block_on(stats::track("", &rest, !args.iter().any(|a| a == "--watch")))?;
            print!("{}", status(&stats::page(None)));
            Ok(())
        }
        "study" => {
            need("chess traps")?;
            let topic = study::clean_topic(&rest)?;
            println!("Looking at {topic} on YouTube. This takes about half a minute…");
            let s = rt.block_on(study::study(&topic, &topic))?;
            println!("\nA normal video there gets about {} views.\n{}\n\nSaved in {}", study::say(s.usual), s.verdict(), crate::config::vault_dir().join(&s.note).display());
            Ok(())
        }
        "tell" => {
            need("the short ones felt boring, what should I try next?")?;
            println!("Thinking…");
            let v = rt.block_on(stats::tell("", &rest))?;
            println!("\n{}", v["answer"].as_str().unwrap_or(""));
            for n in v["notes"].as_array().into_iter().flatten() {
                println!("  See the note: {}", n["title"].as_str().unwrap_or(""));
            }
            Ok(())
        }
        "notes" => {
            let l = if rest.is_empty() { library::notes() } else { library::search(&rest, None, 12) };
            match (rest.is_empty(), l.first()) {
                (false, Some(n)) => {
                    println!("{}\n", n.body.trim());
                    for o in l.iter().skip(1).take(5) {
                        println!("Also: {}", o.title);
                    }
                }
                (false, None) => println!("Nothing about that yet. Try: cutloop study {rest}"),
                _ => l.iter().for_each(|n| println!("{}", n.title)),
            }
            Ok(())
        }
        "address" => address(rt, &rest),
        "ui" => ui(rt),
        other => Err(format!("I don't know the command {other}.")),
    }
}

fn ask(question: &str) -> Result<String, String> {
    print!("{question}");
    std::io::stdout().flush().ok();
    let mut s = String::new();
    match std::io::stdin().lock().read_line(&mut s) {
        Ok(0) | Err(_) => Err("Stopped.".into()),
        Ok(_) => Ok(s.trim().to_string()),
    }
}

/// Read a password without showing it.
pub fn ask_hidden(question: &str) -> Result<String, String> {
    if !std::io::stdin().is_terminal() {
        return ask(question);
    }
    print!("{question}");
    std::io::stdout().flush().ok();
    ratatui::crossterm::terminal::enable_raw_mode().map_err(|e| e.to_string())?;
    let mut s = String::new();
    let r = loop {
        match event::read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Enter => break Ok(s),
                KeyCode::Esc => break Err("Stopped.".to_string()),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break Err("Stopped.".to_string()),
                KeyCode::Backspace => {
                    s.pop();
                }
                KeyCode::Char(c) => s.push(c),
                _ => {}
            },
            Ok(_) => {}
            Err(e) => break Err(e.to_string()),
        }
    };
    let _ = ratatui::crossterm::terminal::disable_raw_mode();
    println!();
    r
}

/// Turn "2", "2 3" or typed words into choices. Out-of-range numbers are ignored.
fn picks(said: &str, n: usize) -> Vec<usize> {
    said.split([' ', ',']).filter_map(|w| w.parse::<usize>().ok()).filter(|i| (1..=n).contains(i)).map(|i| i - 1).collect()
}

fn start(rt: &Runtime) -> Result<(), String> {
    println!("Five quick questions. Press Enter on any of them and I'll pick for you.\n");
    let mut a = starter::Answers::default();
    let niches = library::niches();
    println!("1. What do you want to make?");
    for (i, n) in niches.iter().enumerate() {
        println!("  {:>2}  {:<22} {}", i + 1, n.title, n.frontmatter["blurb"].as_str().unwrap_or(""));
    }
    let said = ask("Number, or your own idea: ")?;
    a.niche = picks(&said, niches.len()).first().map(|i| niches[*i].title.clone()).unwrap_or(said);
    println!("\n2. Where do you want to post?");
    starter::PLATFORMS.iter().enumerate().for_each(|(i, p)| println!("  {:>2}  {}", i + 1, p.1));
    a.platforms = picks(&ask("Numbers, like 1 2: ")?, starter::PLATFORMS.len()).into_iter().map(|i| starter::PLATFORMS[i].0.to_string()).collect();
    println!("\n3. What language are your videos in?");
    println!("  {}", starter::LANGUAGES.iter().enumerate().map(|(i, l)| format!("{} {}", i + 1, l.1)).collect::<Vec<_>>().join("   "));
    a.language = picks(&ask("Number (Enter for English): ")?, starter::LANGUAGES.len()).first().map(|i| starter::LANGUAGES[*i].0.to_string()).unwrap_or("en".into());
    println!("\n4. How much time do you have?");
    starter::PACES.iter().enumerate().for_each(|(i, p)| println!("  {:>2}  {}", i + 1, p.1));
    a.time = picks(&ask("Number: ")?, starter::PACES.len()).first().map(|i| starter::PACES[*i].0.to_string()).unwrap_or("little".into());
    a.name = ask("\n5. What should it be called? ")?;
    println!("\nPlanning your channel{}…", if a.niche.is_empty() { ". I'm looking at a few niches on YouTube, so give me up to 40 seconds" } else { "" });
    let p = rt.block_on(starter::begin(a))?;
    let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
    println!("\n{}\n{}, {} videos a week. {}\n\nFirst videos to make:", s("name"), s("niche"), p["per_week"], s("why"));
    for (i, x) in p["ideas"].as_array().into_iter().flatten().enumerate() {
        println!("  {}. {}", i + 1, x.as_str().unwrap_or(""));
    }
    println!("\nAbout text: {}\nPicture: {}\n\nSaved in {}\nNext: cutloop setup --yes   installs what CutLoop needs.", s("bio"), s("picture"), vault::channel_dir(&s("slug")).join("Your plan.md").display());
    Ok(())
}

/// Put the dashboard on a web address from a computer with no screen.
fn address(rt: &Runtime, host: &str) -> Result<(), String> {
    if host.is_empty() {
        let v = domain::view();
        println!("{}", match (v["stays_on"].as_bool(), v["host"].as_str()) {
            (Some(true), Some(h)) => format!("https://{h}  (on while CutLoop is running)"),
            _ => "No web address yet. Like this: cutloop address clips.yourdomain.com".into(),
        });
        return Ok(());
    }
    let host = domain::tidy_host(host)?;
    if domain::program().is_none() {
        return Err("Cloudflare's program isn't installed. Run: cutloop setup --yes --with-remote".into());
    }
    if !crate::auth::is_password_enabled() {
        println!("First, a password. Without one, anybody who finds the address could use your CutLoop.");
        new_password()?;
    }
    if domain::view()["logged_in"] != true {
        let link = rt.block_on(domain::login())?;
        println!("\nOpen this on any phone or computer, log in to Cloudflare, pick your domain and press Authorize:\n\n{link}\n\nWaiting…");
        rt.block_on(async {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let v = domain::view();
                if v["logged_in"] == true {
                    return Ok(());
                }
                if v["waiting"] != true {
                    return Err(v["login_error"].as_str().unwrap_or("The login didn't finish.").to_string());
                }
            }
        })?;
    }
    rt.block_on(domain::connect(&host))?;
    // This command is about to end. The running CutLoop picks the address up by itself.
    remote::stop_tunnel();
    println!("\nDone. https://{host} works within a minute, as long as CutLoop is running.");
    Ok(())
}

pub fn new_password() -> Result<(), String> {
    let one = ask_hidden("New password (at least 8 characters): ")?;
    if ask_hidden("Same again: ")? != one {
        return Err("Those two don't match.".into());
    }
    crate::auth::set_password(&one)
}

// ------------------------------------------------------------------ words for the screen

fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.into() } else { s.chars().take(n.saturating_sub(1)).collect::<String>().trim_end().to_string() + "…" }
}

fn versus(v: &Value) -> String {
    if v["new"] == true { "new".into() } else { v["times"].as_f64().map(|t| format!("{t:.1}x")).unwrap_or_default() }
}

pub fn status(p: &Value) -> String {
    let t = &p["total"];
    let mut o = String::new();
    if p["channels"].as_array().is_none_or(|c| c.is_empty()) {
        return "No channels yet. Like this: cutloop track https://www.youtube.com/@yourchannel\n".into();
    }
    if t["channels"].as_i64() > Some(0) {
        o += &format!("{} views on {} videos, {} posted in the last 30 days\n", study::say(t["views"].as_f64().unwrap_or(0.0)), t["videos"], t["month"]);
    }
    for c in p["channels"].as_array().into_iter().flatten() {
        o += &format!("\n{}{}\n", c["name"].as_str().unwrap_or(""), if c["mine"] == true { "" } else { "  (watching)" });
        o += &match c["usual"].as_f64() {
            Some(u) => format!("  A normal video gets about {}\n", study::say(u)),
            None => "  Not enough older videos to know what's normal yet\n".into(),
        };
        for x in c["patterns"].as_array().into_iter().flatten() {
            o += &format!("  {}\n", pattern(x));
        }
    }
    if let Some(l) = p["todo"].as_array().filter(|l| !l.is_empty()) {
        o += "\nWhat to do next\n";
        for t in l {
            o += &format!("  - {}\n    {}\n", t["what"].as_str().unwrap_or(""), t["why"].as_str().unwrap_or(""));
        }
    }
    o
}

fn pattern(x: &Value) -> String {
    format!("{} got {}", x["what"].as_str().unwrap_or(""), crate::patterns::against(x["times"].as_f64().unwrap_or(1.0), x["than"].as_str().unwrap_or("")))
}

// ------------------------------------------------------------------ full screen

const BLADE: Color = Color::Rgb(255, 91, 56);
const TAPE: Color = Color::Rgb(246, 227, 207);
const INK: Color = Color::Rgb(42, 16, 25);
const DIM: Color = Color::Rgb(176, 142, 156);
const PAGES: [&str; 3] = ["Numbers", "Notes", "Tell it"];

struct Screen {
    tab: usize,
    data: Value,
    notes: Vec<vault::VaultNote>,
    videos: ListState,
    note: ListState,
    down: u16,
    find: String,
    typed: String,
    busy: bool,
    say: String,
}

impl Screen {
    fn new(data: Value, notes: Vec<vault::VaultNote>) -> Self {
        let first = || ListState::default().with_selected(Some(0));
        Screen { tab: 0, data, notes, videos: first(), note: first(), down: 0, find: String::new(), typed: String::new(), busy: false, say: String::new() }
    }

    fn shown(&self) -> Vec<&vault::VaultNote> {
        let q = self.find.to_lowercase();
        self.notes.iter().filter(|n| q.is_empty() || n.title.to_lowercase().contains(&q)).collect()
    }

    /// Returns what the person sent, if they just sent something. `None` in the outer option quits.
    fn key(&mut self, k: KeyEvent) -> Option<Option<String>> {
        let ctrl_c = k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl_c || k.code == KeyCode::Esc {
            return None;
        }
        self.say.clear();
        let n = self.shown().len();
        match (self.tab, k.code) {
            (_, KeyCode::Tab | KeyCode::Right) => {
                self.tab = (self.tab + 1) % PAGES.len();
                self.down = 0;
            }
            (_, KeyCode::BackTab | KeyCode::Left) => {
                self.tab = (self.tab + PAGES.len() - 1) % PAGES.len();
                self.down = 0;
            }
            (0, KeyCode::Down) => self.videos.select_next(),
            (0, KeyCode::Up) => self.videos.select_previous(),
            (1, KeyCode::Down) => {
                let i = self.note.selected().unwrap_or(0);
                self.note.select(Some((i + 1).min(n.saturating_sub(1))));
                self.down = 0;
            }
            (1, KeyCode::Up) => {
                self.note.select_previous();
                self.down = 0;
            }
            // A note counts lines from its top, the conversation counts them from its newest line.
            (1, KeyCode::PageDown) | (2, KeyCode::PageUp) => self.down = self.down.saturating_add(8),
            (1, KeyCode::PageUp) | (2, KeyCode::PageDown) => self.down = self.down.saturating_sub(8),
            (1, KeyCode::Char(c)) => {
                self.find.push(c);
                self.note.select(Some(0));
                self.down = 0;
            }
            (1, KeyCode::Backspace) => {
                self.find.pop();
            }
            (2, KeyCode::Char(c)) if self.typed.chars().count() < 1000 => self.typed.push(c),
            (2, KeyCode::Backspace) => {
                self.typed.pop();
            }
            (2, KeyCode::Enter) if !self.busy && !self.typed.trim().is_empty() => return Some(Some(std::mem::take(&mut self.typed))),
            _ => {}
        }
        Some(None)
    }

    fn draw(&mut self, f: &mut Frame) {
        let [top, body, foot] = Layout::vertical([Constraint::Length(2), Constraint::Min(3), Constraint::Length(1)]).areas(f.area());
        let mut tabs = vec![Span::styled(" CutLoop  ", Style::new().fg(BLADE).add_modifier(Modifier::BOLD))];
        for (i, p) in PAGES.iter().enumerate() {
            tabs.push(Span::styled(format!(" {p} "), if i == self.tab { Style::new().fg(INK).bg(TAPE).add_modifier(Modifier::BOLD) } else { Style::new().fg(DIM) }));
            tabs.push(" ".into());
        }
        f.render_widget(Line::from(tabs), top);
        match self.tab {
            0 => self.numbers(f, body),
            1 => self.library(f, body),
            _ => self.talk(f, body),
        }
        let keys = ["Tab: next page   Up/Down: videos   Esc: quit", "Type to search   Up/Down: pick   PgUp/PgDn: read   Tab: next page   Esc: quit", "Enter: send   PgUp/PgDn: read   Tab: next page   Esc: quit"][self.tab];
        f.render_widget(Line::styled(format!(" {}", if self.say.is_empty() { keys } else { &self.say }), Style::new().fg(DIM)), foot);
    }

    fn numbers(&mut self, f: &mut Frame, at: Rect) {
        let videos = self.data["videos"].as_array().cloned().unwrap_or_default();
        let wide = at.width >= 90;
        let [a, b] = if wide { Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(at) } else { Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(at) };
        f.render_widget(Paragraph::new(status(&self.data)).wrap(Wrap { trim: false }).block(boxed("How it's going")), a);
        let room = (b.width as usize).saturating_sub(34).max(10);
        let items: Vec<ListItem> = videos
            .iter()
            .map(|v| {
                let t = v["times"].as_f64().unwrap_or(0.0);
                // Each step right doubles. The middle is the channel's usual.
                let fill = ((t.max(0.06).log2() + 4.0).clamp(0.0, 8.0)).round() as usize;
                let colour = if v["new"] == true { DIM } else if t >= 1.0 { BLADE } else { TAPE };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{:<8} ", "█".repeat(fill)), Style::new().fg(colour)),
                    Span::raw(format!("{:>6} {:>12}  ", versus(v), study::say(v["views"].as_f64().unwrap_or(0.0)))),
                    Span::raw(cut(v["title"].as_str().unwrap_or(""), room)),
                ]))
            })
            .collect();
        let empty = items.is_empty();
        f.render_stateful_widget(List::new(items).highlight_style(Style::new().add_modifier(Modifier::REVERSED)).block(boxed("Videos against your usual")), b, &mut self.videos);
        if empty {
            f.render_widget(Paragraph::new("Nothing to show yet.").style(Style::new().fg(DIM)), b.inner(ratatui::layout::Margin::new(2, 2)));
        }
    }

    fn library(&mut self, f: &mut Frame, at: Rect) {
        let [a, b] = Layout::horizontal([Constraint::Length(30.min(at.width / 2)), Constraint::Min(10)]).areas(at);
        let names: Vec<ListItem> = self.shown().iter().map(|n| ListItem::new(cut(&n.title, a.width.saturating_sub(4) as usize))).collect();
        let body = self.shown().get(self.note.selected().unwrap_or(0)).map(|n| n.body.clone()).unwrap_or("Nothing about that yet.".into());
        let title = if self.find.is_empty() { "Notes".to_string() } else { format!("Notes: {}", self.find) };
        f.render_stateful_widget(List::new(names).highlight_style(Style::new().fg(INK).bg(TAPE)).block(boxed(&title)), a, &mut self.note);
        f.render_widget(Paragraph::new(pretty(&body)).wrap(Wrap { trim: false }).scroll((self.down, 0)).block(boxed("")), b);
    }

    fn talk(&mut self, f: &mut Frame, at: Rect) {
        let [a, b] = Layout::vertical([Constraint::Min(3), Constraint::Length(5)]).areas(at);
        let mut l: Vec<Line> = Vec::new();
        for t in self.data["talk"].as_array().into_iter().flatten() {
            let you = t["who"] == "you";
            l.push(Line::styled(if you { "You" } else { "CutLoop" }, Style::new().fg(if you { TAPE } else { BLADE }).add_modifier(Modifier::BOLD)));
            l.extend(t["words"].as_str().unwrap_or("").lines().map(|x| Line::raw(x.to_string())));
            l.push(Line::raw(""));
        }
        if l.is_empty() {
            l.push(Line::styled("Say what worked, what felt off, or what to try. It's kept in your notes.", Style::new().fg(DIM)));
        }
        if self.busy {
            l.push(Line::styled("Thinking…", Style::new().fg(DIM)));
        }
        // Stay at the newest line unless the person scrolled up.
        let width = a.width.saturating_sub(4).max(1) as usize;
        let tall: usize = l.iter().map(|x| x.width().div_ceil(width).max(1)).sum();
        let end = (tall as u16).saturating_sub(a.height.saturating_sub(2));
        // Past the oldest line there's nothing, and PageDown would have to undo every extra press first.
        self.down = self.down.min(end);
        f.render_widget(Paragraph::new(l).wrap(Wrap { trim: false }).scroll((end.saturating_sub(self.down), 0)).block(boxed("Tell it what you think")), a);
        f.render_widget(Paragraph::new(format!("{}▏", self.typed)).wrap(Wrap { trim: false }).block(boxed("Your message")), b);
    }
}

fn boxed(title: &str) -> Block<'_> {
    Block::bordered().border_style(Style::new().fg(DIM)).title(title).padding(Padding::horizontal(1))
}

/// Headings stand out, and links lose their brackets.
fn pretty(md: &str) -> Vec<Line<'static>> {
    md.trim()
        .lines()
        .map(|l| {
            let head = l.starts_with('#');
            let t = l.trim_start_matches('#').replace("**", "").replace("[[", "").replace("]]", "");
            if head { Line::styled(t.trim().to_string(), Style::new().fg(BLADE).add_modifier(Modifier::BOLD)) } else { Line::raw(t) }
        })
        .collect()
}

fn ui(rt: &Runtime) -> Result<(), String> {
    if !std::io::stdout().is_terminal() {
        return Err("This one needs a real terminal window. Try: cutloop status".into());
    }
    let mut s = Screen::new(stats::page(None), library::notes());
    let (tx, rx) = mpsc::channel::<Result<Value, String>>();
    let mut term = ratatui::init();
    let mut looked = db::now_f64();
    let end = loop {
        if let Err(e) = term.draw(|f| s.draw(f)) {
            break Err(e.to_string());
        }
        while let Ok(r) = rx.try_recv() {
            s.busy = false;
            s.down = 0;
            if let Err(e) = r {
                s.say = e;
            }
            s.data = stats::page(None);
        }
        if db::now_f64() - looked > 60.0 {
            looked = db::now_f64();
            s.data = stats::page(None);
        }
        match event::poll(Duration::from_millis(200)) {
            Ok(false) => continue,
            Err(e) => break Err(e.to_string()),
            Ok(true) => {}
        }
        if let Ok(Event::Key(k)) = event::read()
            && k.kind != KeyEventKind::Release
        {
            match s.key(k) {
                None => break Ok(()),
                Some(None) => {}
                Some(Some(words)) => {
                    s.busy = true;
                    let tx = tx.clone();
                    if let Some(t) = s.data["talk"].as_array_mut() {
                        t.push(serde_json::json!({"who": "you", "words": words}));
                    }
                    rt.spawn(async move {
                        let _ = tx.send(stats::tell("", &words).await);
                    });
                }
            }
        }
    };
    ratatui::restore();
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    fn page() -> Value {
        json!({
            "total": {"views": 12000, "videos": 30, "month": 4, "channels": 1},
            "channels": [{"name": "Loud Garage", "mine": true, "usual": 400.0, "patterns": [{"what": "Titles that ask a question", "than": "titles that don't", "times": 2.0}]}],
            "todo": [{"what": "Make a follow-up", "why": "It got 5 times what's normal"}],
            "videos": [{"title": "Why turbos whistle", "views": 2000, "times": 5.0, "new": false}, {"title": "Brand new", "views": 3, "times": 0.01, "new": true}],
            "talk": [{"who": "you", "words": "hello"}, {"who": "cutloop", "words": "hi there"}],
        })
    }

    fn see(s: &mut Screen, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| s.draw(f)).unwrap();
        t.backend().buffer().content().chunks(w as usize).map(|r| r.iter().map(|c| c.symbol()).collect::<String>() + "\n").collect()
    }

    fn press(s: &mut Screen, c: KeyCode) -> Option<Option<String>> {
        s.key(KeyEvent::new(c, KeyModifiers::NONE))
    }

    #[test]
    fn every_page_draws_at_any_size() {
        let notes = vec![vault::VaultNote { title: "Cars".into(), body: "# Cars\nHow [[Hooks]] work".into(), ..Default::default() }];
        let mut s = Screen::new(page(), notes);
        let v = see(&mut s, 120, 30);
        assert!(v.contains("Loud Garage") && v.contains("Why turbos whistle") && v.contains("5.0x"), "{v}");
        press(&mut s, KeyCode::Tab);
        assert!(see(&mut s, 120, 30).contains("How Hooks work"));
        press(&mut s, KeyCode::Tab);
        assert!(see(&mut s, 120, 30).contains("hi there"));
        for (w, h) in [(1, 1), (10, 4), (40, 12), (300, 80)] {
            for _ in 0..3 {
                press(&mut s, KeyCode::Tab);
                see(&mut s, w, h);
            }
        }
    }

    #[test]
    fn typing_sends_once_and_escape_quits() {
        let mut s = Screen::new(page(), vec![]);
        press(&mut s, KeyCode::BackTab);
        for c in "hey q".chars() {
            assert_eq!(press(&mut s, KeyCode::Char(c)), Some(None), "letters never quit");
        }
        assert_eq!(press(&mut s, KeyCode::Enter), Some(Some("hey q".into())));
        assert_eq!(press(&mut s, KeyCode::Enter), Some(None));
        assert_eq!(press(&mut s, KeyCode::Esc), None);
    }

    #[test]
    fn page_up_shows_older_messages() {
        let mut p = page();
        p["talk"] = json!([{"who": "cutloop", "words": (0..60).map(|i| format!("line {i}.")).collect::<Vec<_>>().join("\n")}]);
        let mut s = Screen::new(p, vec![]);
        press(&mut s, KeyCode::Tab);
        press(&mut s, KeyCode::PageDown);
        press(&mut s, KeyCode::Tab);
        assert!(see(&mut s, 80, 20).contains("line 59."), "opens at the newest line, wherever the notes were");
        press(&mut s, KeyCode::PageUp);
        let v = see(&mut s, 80, 20);
        assert!(v.contains("line 45.") && !v.contains("line 59."), "{v}");
        press(&mut s, KeyCode::PageDown);
        assert!(see(&mut s, 80, 20).contains("line 59."));
    }

    #[test]
    fn reads_choices() {
        assert_eq!(picks("2, 3 9", 3), vec![1, 2]);
        assert!(picks("", 3).is_empty() && picks("0", 3).is_empty() && picks("old cars", 3).is_empty());
    }

    #[test]
    fn status_is_plain() {
        let t = status(&page());
        assert!(t.contains("Titles that ask a question got 2.0 times the views of titles that don't"), "{t}");
        assert!(status(&json!({"channels": []})).starts_with("No channels yet"));
    }
}
