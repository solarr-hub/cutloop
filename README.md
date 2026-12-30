<p align="center"><img src="docs/img/banner.svg" alt="CutLoop. Paste a stream, get clips. It learns what you like." width="100%"></p>

<p align="center">
  <a href="https://github.com/solarr-hub/cutloop/releases/latest"><img src="https://img.shields.io/github/v/release/solarr-hub/cutloop?style=flat-square&label=download&color=ff5b38&labelColor=24101d" alt="Latest version"></a>
  <a href="https://github.com/solarr-hub/cutloop/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/solarr-hub/cutloop/ci.yml?branch=main&style=flat-square&label=tests&labelColor=24101d" alt="Tests"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/solarr-hub/cutloop?style=flat-square&color=6fdcc0&labelColor=24101d" alt="License"></a>
</p>

CutLoop finds the best moments in a stream and turns them into Shorts. You tap Good or Bad, and it gets better at picking. It's free, and it runs on your computer.

## Get it

**Windows.** Open PowerShell and paste:

```powershell
irm https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install.ps1 | iex
```

**Mac or Linux.** Open a terminal and paste:

```bash
curl -fsSL https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install.sh | bash
```

Then open CutLoop and answer five questions. It checks your PC and installs the rest. On a Mac it does that with [Homebrew](https://brew.sh), so get that first.

<details>
<summary><b>Proxmox, Linux server, Windows Server, Docker</b></summary>

These start with the computer. The three installers make a password for you and show it once.

**Proxmox.** In the Proxmox shell. It makes a small container and puts CutLoop in it.

```bash
bash -c "$(curl -fsSL https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/proxmox.sh)"
```

**Linux server** with systemd:

```bash
curl -fsSL https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install-server-linux.sh | bash
```

**Windows Server.** In PowerShell as administrator:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install.ps1))) -Server
```

**Docker.** This one doesn't make a password for you, so set one before you start it. Without one, anybody who can reach it can use it.

```bash
git clone https://github.com/solarr-hub/cutloop && cd cutloop && cp .env.example .env
docker compose run --rm cutloop cutloop set-password
docker compose up -d
```

Only this computer can open it. To use it from others, see the note beside the port in `docker-compose.yml`.

</details>

## Paste a stream, get clips

<img src="docs/img/wall.jpg" alt="The clip wall: a graph of the stream with its best moments marked, and a card for each one" width="100%">

Each card says why it was picked. Tap **Good** or **Bad**, press **Make clip**, and you get an upright video with captions.

How it finds them, best evidence first:

1. **What viewers clipped.** If the stream was on Twitch, CutLoop finds the clips people made of it and works out where each one sits by its sound. This works on your own recording or a YouTube upload too: just type the Twitch name.
2. **What viewers replayed** on YouTube, and when chat went wild.
3. **A guess.** With neither, it looks for stretches that stay lively, and an AI reads what was said and nudges the order. The AI is on your PC unless you pick an online one. In a test on 20 big Twitch streams, about one guess in seven was something viewers had clipped, against one in eighteen by luck. So the card says it's a guess, and the first two are worth much more.

Seen a clip you wish you'd made? Paste its link under **Clips I like** and the AI goes by it.

## Make it look like yours

<img src="docs/img/looks.jpg" alt="Sixteen caption looks, each one playing on the stream you're clipping" width="100%">

There are 16 caption looks, and you see each one move on your own stream before you pick. Change the font, colours, motion and boxes to make your own, use your own font files, and share a look as one small file.

Then change anything about a clip:

- **Edit the words.** Tap a word to cut it out of the video. Fix a wrong one, and it can remember the spelling.
- **Shape.** It finds the streamer's camera and puts the face on top with the game below. If it's wrong, drag a box once and it remembers for that streamer.
- **Zoom, bar and name.** Zoom in on the loud moments, add a progress bar, put a name on it.
- **Older versions.** Every change is kept, so you can go back.

Looking for one thing they said? Type it, and clip it right there.

If you play on the same computer, CutLoop waits while a game fills the screen and carries on when you're done.

## See what's working

<img src="docs/img/numbers.jpg" alt="The Numbers page: total views, what to do next, and how each video did" width="100%">

Paste your YouTube or TikTok channel link. No login. CutLoop shows your views and uploads, how each video did against your usual, and which habits go with more views. If luck could explain a pattern, it doesn't show it. Tell it what you think in your own words and it remembers.

## Start a channel

<img src="docs/img/start.jpg" alt="Setup asking what you want to make, with niches to tap and a Pick for me button" width="100%">

What do you want to make, where do you want to post, what language, how much time do you have, what's it called. Every question has **Pick for me**. You get a plan with your first videos.

## It comes knowing things

<img src="docs/img/notes.jpg" alt="The Notes page, with a list of niches on the left and a note open" width="100%">

There are 48 starter notes on niches, video formats, skills and platforms: cars, chess, Roblox stories, Blender animation, stream clips and more. Press **Study a niche** and it reads YouTube's public search to see how crowded a topic is right now. Everything is a plain text file you can open in [Obsidian](https://obsidian.md) and change.

The starter notes are good habits, not proven laws. Your own results count for more.

## Use it from anywhere

Put the dashboard on your own domain through Cloudflare. Press **Go online**, sign in to Cloudflare, type the address you want. You need a domain that's already on Cloudflare, and CutLoop won't go online without a password.

Prefer the terminal?

```text
cutloop ui                  your numbers, notes and questions
cutloop start               plan a channel
cutloop status              your views and what to do next
cutloop study chess traps   see how a niche is doing
cutloop tell "the long ones feel slow"
cutloop --server            start CutLoop without a window
cutloop help                everything else
```

To find and make clips, open the dashboard in a browser. The terminal doesn't do that part.

If a Mac says `command not found`, run this once and open a new terminal: `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zprofile`

## What stays on your computer

Your videos, notes and numbers do, and so does the AI unless you pick an online one. These things go out:

- Getting a stream or reading a public page contacts that site.
- If you pick an online writing AI, it's sent what it needs to answer. For clips, that's what was said in the stream, its title, words from clips you liked, changes you ask for, and parts of your channel's rules and notes. When you ask about your channel, it's your channel names, views and video titles, parts of your notes, and things you told CutLoop before. It never gets the video itself.
- If you pick an online voice, it's sent the words to say.
- If you set up another AI service yourself under `/studio`, it's sent the same things. One that looks at your clips is sent still pictures from them.
- The AI and voice that run on your PC send nothing.
- When you connect a posting service, it gets the clips you post.
- A few times a day it asks GitHub if there's a new version. To turn that off, put `/studio` after CutLoop's address, then open Settings, App Updates, Automatic Update Preferences.

## What you need

| | |
|---|---|
| **Computer** | Windows 10 or 11, Windows Server 2022 or 2025, a recent macOS (Apple or Intel), or a recent 64-bit Linux |
| **On a Mac** | [Homebrew](https://brew.sh). Setup uses it to install the video engine and the listener |
| **Memory** | 16 GB for the AI on your PC. With less than 12 GB, setup suggests an online one instead |
| **Space** | About 20 GB, more if you keep long streams |
| **Graphics card** | Not needed. An NVIDIA card with 8 GB or more makes it much faster |

Setup looks at your PC and picks an AI that fits.

## Good to know

- Views come from public pages. YouTube rounds big numbers, so they're close, not exact. Instagram hides its numbers unless you log in, so CutLoop can't read those.
- It can line up as many posts as you like, but every platform has its own daily limit.
- Ask before you clip someone else's stream. Many streamers are happy with it, and some have rules.
- The pictures here are the real app with a made-up channel and made-up numbers.

[What changed](CHANGELOG.md) · [Help out](CONTRIBUTING.md) · [MIT license](LICENSE)
