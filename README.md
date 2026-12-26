<div align="center">

# Zwifty for Discord

**Music, world radio, news with a quiz, levels with rank cards, welcome cards and prayer
reminders, in one Rust bot.**

![Rust](https://img.shields.io/badge/Rust-2024_edition-000000?logo=rust&logoColor=white)
![serenity](https://img.shields.io/badge/serenity-0.12-5865F2?logo=discord&logoColor=white)
![poise](https://img.shields.io/badge/poise-0.7-5865F2?logo=discord&logoColor=white)
![songbird](https://img.shields.io/badge/songbird-0.6-5865F2?logo=discord&logoColor=white)
![Tokio](https://img.shields.io/badge/Tokio-async-FFD60A)
![SQLite](https://img.shields.io/badge/SQLite-bundled-003B57?logo=sqlite&logoColor=white)
![FFmpeg](https://img.shields.io/badge/FFmpeg-audio-007808?logo=ffmpeg&logoColor=white)
![yt-dlp](https://img.shields.io/badge/yt--dlp-YouTube-FF0000?logo=youtube&logoColor=white)
![resvg](https://img.shields.io/badge/resvg-cards-FFD60A)
![macOS](https://img.shields.io/badge/hosted_on-macOS_launchd-000000?logo=apple&logoColor=white)

<img src="docs/rank-card.png" alt="A rank card: avatar, name, rank, a progress bar and the level" width="640">

<img src="docs/welcome-card.png" alt="A welcome card: avatar, the word WELCOME, the member's name and number" width="640">

</div>

Zwifty is the Discord bot of the Zwifty family. It plays music from YouTube, streams radio
stations from every country, posts each new Zwifty Instants story in a channel and makes quiz
questions from them, gives members XP, levels, roles and a rank card for chatting, welcomes new
members with a card, reminds the server of prayer times in text and in voice, and hands out memes.

## What it does

Commands are typed in chat after the prefix `!z`, for example `!z play never gonna give you up`.
`!z` on its own lists them all. Every command is also a slash command (`/play`), and mentioning
the bot works in place of the prefix.

| Feature | Commands | How |
|---|---|---|
| **Music** | `!z play` (YouTube link, playlist or song name), `!z pause`, `!z resume`, `!z skip`, `!z stop`, `!z queue`, `!z nowplaying`, `!z remove 3`, `!z shuffle`, `!z loop`, `!z volume 80`, `!z leave` | `yt-dlp` fetches the audio, `ffmpeg` decodes it. One queue per server. The bot stays in the voice channel until someone sends `!z leave`. |
| **World radio** | `!z radio play BBC World Service`, `!z radio top` (add a country code or a genre: `!z radio top BD`, `!z radio top jazz`; it comes with a pick menu), `!z radio stop` | Stations come from [Radio Browser](https://www.radio-browser.info), a free community directory of tens of thousands of stations. `/radio play` suggests stations while you type. |
| **Zwifty news** | `!z news channel`, `!z news latest`, `!z news status`, `!z news off` | Every two minutes the bot reads the Facebook page and sends each new post, once, to the chosen channel: caption, poster and a button to the post. |
| **News quiz** | `!z quiz`, `!z quiztop` | A sentence from a recent story with a number or a place left out, and four buttons. Everyone answers once within 20 seconds; a right answer earns 20 XP. |
| **Levels** | `!z rank`, `!z leaderboard`, `!z levelups on` or `off` | A message earns 15 to 25 XP, at most once a minute per member. Commands for the bot earn none. `!z rank` draws a card. Only the count is kept: no message text is stored. |
| **Level roles** | `!z levelrole add 10 @Regular`, `!z levelrole remove 10`, `!z levelrole list` | A member who reaches the level gets the role, and gets it back after leaving and rejoining. You need Manage Roles in the whole server. You can make a reward only of a role below your own highest one, and a role with moderation or management permissions only as an administrator. |
| **Welcome cards** | `!z welcome channel`, `!z welcome test`, `!z welcome off` | Each new member is greeted in the chosen channel with a card that carries their avatar, name and member number. |
| **Prayer times** | `!z namaz`, `!z namaz reminders on` or `off`, `!z namaz voice on` or `off`, `!z namaz city Sylhet` | See [Prayer reminders](#prayer-reminders). |
| **Fun** | `!z meme` (from a subreddit if you name one: `!z meme ProgrammerHumor`) | Adult and hidden posts are never shown. |
| **General** | `!z help`, `!z ping` | |

Short forms: `!z p` (play), `!z q` (queue), `!z np` (nowplaying), `!z vol` (volume), `!z lb`
(leaderboard), `!z qtop` (quiztop), `!z salah` or `!z prayer` (namaz). Capital letters work too
(`!Z Play`).

The settings commands (`news channel`, `news off`, `levelups`, `welcome channel`, `welcome off`,
and the `namaz` switches) are for members who may manage the server; `levelrole` is for members
who may manage roles.

### Prayer reminders

At each of the five prayer times the bot does two things in every server:

- **In text**, it posts a short reminder in the text channel where members talked most in the
  last few hours. Recent messages count for more than older ones, and only the number of
  messages per channel per hour is kept.
- **In voice**, it joins the voice channel with the most people, says that it is time for the
  prayer and that prayer comes first, pauses, gives salam, says the reminder again, says Khoda
  Hafez, and leaves. If it was already playing there, the music goes very quiet under the words
  and then comes back, and the bot stays.

Times are worked out on the computer itself, with no outside service: Karachi method (18° for
Fajr and Isha), Hanafi Asr, Bangladesh time. They can differ by a minute or two from a mosque's
timetable. The city is one of the eight divisional cities (Dhaka unless changed with
`!z namaz city`). On Fridays the midday reminder is for Jummah. Reminders are on by default;
`!z namaz reminders off` and `!z namaz voice off` turn each kind off for a server.

## Tech stack

| Part | Built with |
|---|---|
| Language | [Rust](https://www.rust-lang.org), 2024 edition, on [Tokio](https://tokio.rs) |
| Discord | [serenity](https://github.com/serenity-rs/serenity) (gateway, HTTP, cache) and [poise](https://github.com/serenity-rs/poise) (prefix and slash commands from one definition) |
| Voice | [songbird](https://github.com/serenity-rs/songbird), including Discord's end-to-end voice encryption, fed by `yt-dlp` and `ffmpeg`. Radio streams reach `ffmpeg` through a built-in filtering proxy, with `ffmpeg` held to it by the system sandbox (`sandbox-exec` on macOS, [Landlock](https://landlock.io) on Linux) |
| Cards | SVG drawn by [resvg](https://github.com/linebender/resvg) with Noto Sans built in; no browser, no image service |
| Data | SQLite through [rusqlite](https://github.com/rusqlite/rusqlite), bundled, in one file |
| Web | [reqwest](https://github.com/seanmonstar/reqwest) for Radio Browser, the Facebook Graph API and the meme service |
| Prayer times | Computed in `src/prayer.rs` from the sun's position |
| Spoken reminders | Sound files in `assets/voice/`, made once by `tools/make-namaz-voice.sh` and built into the program |
| Hosting | A `launchd` service on a Mac (`deploy/`) |

## Set it up

### 1. Create the bot on Discord (once)

1. Open the [Discord Developer Portal](https://discord.com/developers/applications) and choose
   **New Application**. Name it `Zwifty`.
2. Open **Bot**, choose **Reset Token**, and copy the token. It is shown only once.
3. On the same page, under *Privileged Gateway Intents*, switch on **Message Content Intent**
   (the bot needs it to see the `!z` commands) and **Server Members Intent** (for the welcome
   cards), and save. Without them Discord refuses the connection and the bot stops with a
   message that says so. The Presence Intent stays off.

### 2. Configure

```sh
cp .env.example .env
```

Put the token in `.env` as `DISCORD_TOKEN`. For news and the quiz, `FB_PAGE_ID` and
`FB_PAGE_TOKEN` are the ID of the Facebook page and a page access token that can read its posts.
While testing, also set `DEV_GUILD_ID` to your server's ID so that slash commands appear at once.
`.env` is never committed.

### 3. Run

The computer needs [Rust](https://rustup.rs), `ffmpeg`, `yt-dlp`, a JavaScript runtime for yt-dlp
(`deno`, or `node`), plus `cmake` and `pkg-config` for the first build.

```sh
cargo run --release
```

The log prints a link that starts with `https://discord.com/oauth2/authorize`. Open it to add the
bot to a server. Then, in that server:

- `!z news channel` in the channel that should get the news;
- `!z welcome channel` in the channel where new members should be welcomed;
- `!z levelrole add 5 @SomeRole` for each role that a level should give. In *Server Settings >
  Roles*, the bot's own role must have **Manage Roles** and must stand above the roles it gives.

## Host it on a Mac

From the development computer, with the Mac reachable as the SSH host `mac`:

```sh
./deploy/push-to-mac.sh
```

This copies the project (with `.env`) to `~/zwifty-bot` on the Mac, installs what is missing with
Homebrew, builds, and installs a background service named `com.zwifty.bot` that starts at login and
restarts if it ever stops. Run the same command again after any change. On the Mac:

```sh
tail -f ~/zwifty-bot/logs/bot.log                      # watch the log
launchctl kickstart -k gui/$(id -u)/com.zwifty.bot     # restart
launchctl bootout gui/$(id -u)/com.zwifty.bot          # stop
```

Two things keep a MacBook serving around the clock:

- **Stay logged in.** The service belongs to the logged-in user. Turn on automatic login
  (System Settings > Users & Groups) so it comes back after a restart.
- **Stay awake.** The service holds the Mac awake while it is on power. A closed lid still puts a
  MacBook to sleep; to stop that, run `sudo pmset -a disablesleep 1` once on the Mac
  (`sudo pmset -a disablesleep 0` undoes it).

Keep `yt-dlp` fresh (`brew upgrade yt-dlp`): YouTube changes often, and an old yt-dlp is the usual
reason music stops working.

## How it is built

```
src/main.rs        startup, shared data, background tasks
src/config.rs      settings from .env
src/audio.rs       YouTube lookup, the yt-dlp/ffmpeg audio road, per-server player, spoken reminders
src/radio.rs       Radio Browser client, and which addresses count as public
src/gate.rs        the proxy that keeps radio streams on the public internet
src/confine.rs     the system sandbox that keeps the radio player behind that proxy
src/news.rs        Facebook page reader and the news watcher
src/quiz.rs        questions made from news stories, and who answered what
src/xp.rs          level maths
src/levels.rs      level roles and level-up messages
src/cards.rs       rank and welcome cards, drawn as pictures
src/welcome.rs     greeting new members
src/prayer.rs      prayer times
src/namaz.rs       prayer reminders, written and spoken
src/db.rs          SQLite: XP, server settings, level roles, quiz scores, channel activity
src/events.rs      messages that earn XP, new members, menu and button presses
src/commands/      one file per feature
assets/            fonts for the cards, sound files for the reminders
tools/             the script that makes the reminder sound files
deploy/            the Mac service
```

Data lives in `data/zwifty-bot.db`.

```sh
cargo test                        # quick tests, no network
cargo test -- --include-ignored   # also the live ones: YouTube, radio, and the Facebook page
                                  # (the last needs FB_PAGE_ID and FB_PAGE_TOKEN in the environment)
```

To add a feature, add a file in `src/commands/` and list its commands in `src/commands/mod.rs`.
Mark each command `slash_command, prefix_command` so that it works both ways. The prefix itself
is the constant `PREFIX` in the same file.

To change what the bot says at prayer times, edit the words or the voice in
`tools/make-namaz-voice.sh` and run it (it needs `uvx` and `ffmpeg`); it writes the six files in
`assets/voice/` again.

## Good to know

- `play` takes YouTube links only. Other links are refused, so the bot cannot be pointed at
  arbitrary addresses. A link is rewritten from its video and playlist IDs before yt-dlp sees
  it, and yt-dlp is limited to its YouTube readers.
- Radio stations come from a list that anyone can add to, so a station must not be a way to
  make the bot fetch from its own computer or home network. Every connection the player makes
  for a stream (the stream itself, a redirect, a reconnect, the parts a playlist names) goes
  through a small proxy inside the bot (`src/gate.rs`). It looks each name up itself, lets the
  connection pass only when every address behind the name is on the public internet, and
  connects to the address it checked. With the proxy gone, nothing plays.
- The player cannot go around that proxy either: it runs under a rule of the operating system
  that allows it one network connection, the one to the proxy (`src/confine.rs`). On macOS
  this is `sandbox-exec`; on Linux it is Landlock, which needs kernel 6.7 or later and limits
  the player to the proxy's port. On a system with neither, radio is off and the log says so
  at startup; music from YouTube is not affected.
- A playlist adds at most 50 tracks at a time.
- The bot never leaves a voice channel by itself, so a radio station left on in an empty channel
  keeps streaming until `!z radio stop` or `!z leave`. A restart of the bot does take it out of
  voice.
- News starts from the moment `!z news channel` is run: older posts are not replayed. After an
  outage, stories older than six hours are skipped instead of arriving in a flood.
- Quiz questions are made by rule, not by a language model: a number or a tagged place is taken
  out of a sentence, and the wrong answers are numbers of the same kind or other places in the
  news. A story with no number and no place gives no question.
- A prayer reminder missed by more than ten minutes (for example during a restart) is skipped.
- Some security bots remove bots that are not verified by Discord. If Zwifty joins and vanishes
  within a minute, look in the server's audit log and add Zwifty to that bot's trusted list.

## Ideas for later

Moderation (warn, mute, ban, auto-mod, logs), reaction roles, polls, giveaways, tickets, custom
commands, Spotify links (matched to YouTube), saved playlists, rejoining voice after a restart,
and quiz questions written by a language model.

## Credits

The cards use [Noto Sans and Noto Sans Bengali](https://fonts.google.com/noto), under the SIL
Open Font License 1.1 (see `assets/fonts/README.md`). Radio stations come from
[Radio Browser](https://www.radio-browser.info).
