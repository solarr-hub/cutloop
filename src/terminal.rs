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

/// Is this a question about the commands, and not one to carry out? `update --help` must never update.
/// Only a word of its own counts, so `tell "what does --help do?"` still works.
pub fn wants_help(args: &[String]) -> bool {
    args.first().is_some_and(|a| a == "help") || args.iter().any(|a| a == "--help" || a == "-h")
}

/// Run one of `COMMANDS`. `args` starts after the command's name.
pub fn run(rt: &Runtime, command: &str, args: &[String]) -> Result<(), String> {
    let rest = args.iter().filter(|a| !a.starts_with("--")).cloned().collect::<Vec<_>>().join(" ");
    let need = |what: &str| if rest.trim().is_empty() { Err(format!("Like this: cutloop {command} {what}")) } else { Ok(()) };
    match command {
        "start" => start(rt),
        "status" => {
            // Only the open app reads channels by itself. With no internet, the saved numbers still show.
            if !stats::due().is_empty() {
                println!("Reading your channels…\n");
                let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(90), stats::catch_up()).await });
            }
            print!("{}", status(&stats::page(None)));
            Ok(())
        }
        "track" => {
            need("https://www.youtube.com/@yourchannel   (add --watch if it isn't yours)")?;
            println!("Reading the channel…");
            let (began, mine) = (db::now_f64(), !args.iter().any(|a| a == "--watch"));
            let t = rt.block_on(stats::track("", &rest, mine))?;
            if t.created < began {
                println!("{}", already(&t, mine));
            }
            print!("{}", status(&stats::page(None)));
            Ok(())
        }
        "study" => {
            need("chess traps")?;
            let topic = study::clean_topic(&rest)?;
            println!("Looking at {topic} on YouTube. This takes about half a minute…");
            let s = rt.block_on(study::study(&topic))?;
            println!("\nI searched for \"{}\". A normal video there gets about {} views.\n{}\n\nSaved in {}", s.searched, study::say(s.usual), s.verdict(), crate::config::vault_dir().join(&s.note).display());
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

/// Adding a channel twice keeps what was said the first time, so say so when it isn't what they asked for now.
fn already(t: &stats::Tracked, mine: bool) -> String {
    let how = if t.mine { "as yours" } else { "as one you only watch" };
    let change = if t.mine == mine { "" } else { " To change that, remove it on the Numbers page and add it again." };
    format!("{} was already here {how}.{change}\n", t.name)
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

/// Ask again until the answer makes sense. The end of the input stops it, so it can't go on forever.
fn ask_until<T>(question: &str, read: impl Fn(&str) -> Result<T, String>) -> Result<T, String> {
    loop {
        match read(&ask(question)?) {
            Ok(v) => return Ok(v),
            Err(why) => println!("{why}"),
        }
    }
}

/// The option somebody meant: its number, or one of its names.
fn one(said: &str, options: &[Vec<&str>]) -> Option<usize> {
    let s = said.trim().to_lowercase();
    match s.parse::<usize>() {
        Ok(n) => (1..=options.len()).contains(&n).then(|| n - 1),
        Err(_) => options.iter().position(|names| names.iter().any(|n| n.to_lowercase() == s)),
    }
}

/// A number is only a choice when it's the whole answer. "5 minute crafts" is somebody's own idea.
fn niche(said: &str, titles: &[String]) -> Result<String, String> {
    match said.parse::<usize>() {
        Ok(n) => n.checked_sub(1).and_then(|i| titles.get(i)).cloned().ok_or(format!("Pick a number from 1 to {}, or type your own idea.", titles.len())),
        Err(_) if said.chars().count() > 60 => Err("That's a bit long. Describe it in a few words.".into()),
        Err(_) => Ok(said.into()),
    }
}

/// "1 2" or "TikTok and Instagram". Nothing typed means "you pick".
fn platforms(said: &str) -> Result<Vec<usize>, String> {
    let options: Vec<Vec<&str>> = starter::PLATFORMS.iter().map(|p| vec![p.0, p.1]).collect();
    let words = said.split([' ', ',', '/', '&', '+']).filter(|w| !w.is_empty() && !["and", "shorts", "reels"].contains(&w.to_lowercase().as_str()));
    words.map(|w| one(w, &options).ok_or(format!("I didn't get \"{w}\". Type the numbers or the names, like 1 2."))).collect()
}

/// The languages' own names are on the screen, but people type "spanish" too.
const IN_ENGLISH: &[(&str, &str)] = &[
    ("es", "Spanish"), ("pt", "Portuguese"), ("fr", "French"), ("de", "German"), ("it", "Italian"), ("nl", "Dutch"), ("pl", "Polish"), ("tr", "Turkish"), ("ru", "Russian"), ("uk", "Ukrainian"),
    ("ar", "Arabic"), ("hi", "Hindi"), ("bn", "Bengali"), ("id", "Indonesian"), ("vi", "Vietnamese"), ("th", "Thai"), ("ja", "Japanese"), ("ko", "Korean"), ("zh", "Chinese"),
];

fn language(said: &str) -> Result<String, String> {
    let options: Vec<Vec<&str>> = starter::LANGUAGES.iter().map(|l| [l.0, l.1].into_iter().chain(IN_ENGLISH.iter().filter(|e| e.0 == l.0).map(|e| e.1)).collect()).collect();
    match said {
        "" => Ok("en".into()),
        _ => one(said, &options).map(|i| starter::LANGUAGES[i].0.to_string()).ok_or(format!("I didn't get \"{said}\". Type one of the numbers.")),
    }
}

fn pace(said: &str) -> Result<String, String> {
    let options: Vec<Vec<&str>> = starter::PACES.iter().map(|p| vec![p.0, p.1.split(':').next().unwrap_or("")]).collect();
    match said {
        "" => Ok("little".into()),
        _ => one(said, &options).map(|i| starter::PACES[i].0.to_string()).ok_or(format!("I didn't get \"{said}\". Type one of the numbers.")),
    }
}

fn start(rt: &Runtime) -> Result<(), String> {
    println!("Five quick questions. Press Enter on any of them and I'll pick for you.\n");
    let mut a = starter::Answers::default();
    let niches = library::niches();
    println!("1. What do you want to make?");
    for (i, n) in niches.iter().enumerate() {
        println!("  {:>2}  {:<22} {}", i + 1, n.title, n.frontmatter["blurb"].as_str().unwrap_or(""));
    }
    let titles: Vec<String> = niches.iter().map(|n| n.title.clone()).collect();
    a.niche = ask_until("Number, or your own idea: ", |s| niche(s, &titles))?;
    println!("\n2. Where do you want to post?");
    starter::PLATFORMS.iter().enumerate().for_each(|(i, p)| println!("  {:>2}  {}", i + 1, p.1));
    a.platforms = ask_until("Numbers, like 1 2: ", platforms)?.into_iter().map(|i| starter::PLATFORMS[i].0.to_string()).collect();
    println!("\n3. What language are your videos in?");
    println!("  {}", starter::LANGUAGES.iter().enumerate().map(|(i, l)| format!("{} {}", i + 1, l.1)).collect::<Vec<_>>().join("   "));
    a.language = ask_until("Number (Enter for English): ", language)?;
    println!("\n4. How much time do you have?");
    starter::PACES.iter().enumerate().for_each(|(i, p)| println!("  {:>2}  {}", i + 1, p.1));
    a.time = ask_until("Number: ", pace)?;
    a.name = ask("\n5. What should it be called? ")?;
    // Without the downloader there's no looking, so don't say there is.
    let look = a.niche.is_empty() && crate::installer::find_tool("yt-dlp").is_some();
    println!("\nPlanning your channel{}…", if look { ". I'll try to look at a few niches on YouTube first, so give me up to 40 seconds" } else { "" });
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
        let when = if t["old"] == true { "in the 30 days before they were read" } else { "in the last 30 days" };
        o += &format!("{} views on {} videos, {} posted {when}\n", study::say(t["views"].as_f64().unwrap_or(0.0)), t["videos"], t["month"]);
    }
    for c in p["channels"].as_array().into_iter().flatten() {
        o += &format!("\n{}{}\n", c["name"].as_str().unwrap_or(""), if c["mine"] == true { "" } else { "  (watching)" });
        if let Some(when) = c["when"].as_str() {
            o += &format!("  Last read {when}\n");
        }
        if let Some(e) = c["error"].as_str().filter(|e| !e.is_empty()) {
            o += &format!("  I couldn't read it again. {e}\n");
        }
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
    let (read_tx, read_rx) = mpsc::channel::<()>();
    if !stats::due().is_empty() {
        s.say = "Reading your channels…".into();
        rt.spawn(async move {
            stats::catch_up().await;
            let _ = read_tx.send(());
        });
    }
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
        let read = read_rx.try_recv().is_ok();
        if read && s.say.starts_with("Reading") {
            s.say.clear();
        }
        if read || db::now_f64() - looked > 60.0 {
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
    fn a_number_inside_an_idea_is_not_a_choice() {
        let t: Vec<String> = (1..=20).map(|i| format!("Niche {i}")).collect();
        for own in ["5 minute crafts", "Top 10 facts", ""] {
            assert_eq!(niche(own, &t).unwrap(), own);
        }
        assert_eq!(niche("5", &t).unwrap(), "Niche 5");
        for no in ["25", "0", "word ".repeat(20).as_str()] {
            assert!(niche(no, &t).is_err(), "{no}");
        }
    }

    #[test]
    fn choices_can_be_typed_as_words() {
        assert_eq!(platforms("1, 3").unwrap(), vec![0, 2]);
        assert_eq!(platforms("youtube shorts and Instagram").unwrap(), vec![0, 2]);
        assert!(platforms("").unwrap().is_empty() && platforms("1 9").is_err() && platforms("myspace").is_err());
        for (said, id) in [("", "en"), ("2", "es"), ("spanish", "es"), ("Español", "es"), ("ES", "es"), ("한국어", "ko")] {
            assert_eq!(language(said).unwrap(), id, "{said}");
        }
        assert!(language("klingon").is_err() && language("99").is_err());
        assert_eq!((pace("").unwrap(), pace("a lot").unwrap(), pace("2").unwrap()), ("little".into(), "lot".into(), "some".into()));
        assert!(pace("whenever").is_err());
        for l in starter::LANGUAGES.iter().filter(|l| l.0 != "en") {
            assert!(IN_ENGLISH.iter().any(|e| e.0 == l.0), "{} has no English name here", l.1);
        }
    }

    #[test]
    fn adding_a_channel_twice_says_what_stayed() {
        let t = |mine| stats::Tracked { name: "Me".into(), mine, ..Default::default() };
        assert_eq!(already(&t(true), true), "Me was already here as yours.\n");
        assert!(already(&t(true), false).contains("remove it") && already(&t(false), true).contains("only watch. To change"));
    }

    #[test]
    fn asking_for_help_never_runs_a_command() {
        let w = |s: &[&str]| wants_help(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert!(w(&["help"]) && w(&["help", "update"]) && w(&["update", "--help"]) && w(&["backup", "-h"]) && w(&["-h"]));
        assert!(!w(&[]) && !w(&["update"]) && !w(&["tell", "what does --help do?"]) && !w(&["tell", "help me"]));
    }

    #[test]
    fn status_is_plain() {
        let t = status(&page());
        assert!(t.contains("Titles that ask a question got 2.0 times the views of titles that don't"), "{t}");
        assert!(status(&json!({"channels": []})).starts_with("No channels yet"));
        let mut old = page();
        old["total"]["old"] = json!(true);
        old["channels"][0]["when"] = json!("21 days ago");
        old["channels"][0]["error"] = json!("I couldn't get online.");
        let t = status(&old);
        assert!(t.contains("Last read 21 days ago") && t.contains("I couldn't get online.") && !t.contains("in the last 30 days"), "{t}");
    }
}
