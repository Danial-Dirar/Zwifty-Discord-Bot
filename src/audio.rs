//! Voice playback: finding YouTube tracks, turning any source into audio, and the per-server
//! player state.
//!
//! Every source takes the same road: a helper process (`yt-dlp` for YouTube, `ffmpeg` alone for a
//! radio stream or a spoken reminder) ends in an `ffmpeg` that writes plain 48 kHz stereo samples
//! to a pipe. ffmpeg
//! understands every container, codec and playlist format a station or YouTube can send, so
//! nothing has to be decoded in this program. A small thread moves the samples from the pipe into
//! memory, and songbird reads from there without ever having to wait.

use std::{
    collections::HashMap,
    io::{self, Read, Write as _},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, RecvTimeoutError, sync_channel},
    },
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use poise::serenity_prelude as serenity;
use serde::Deserialize;
use songbird::{
    Call, Event, EventContext, EventHandler, Songbird, TrackEvent,
    input::{
        AudioStream, AudioStreamError, AuxMetadata, Compose, Input, RawAdapter,
        core::io::{MediaSource, ReadOnlySource},
    },
    tracks::{Track, TrackHandle},
};

use crate::config::Config;

/// Most tracks one `play` may add from a playlist.
pub const PLAYLIST_LIMIT: usize = 50;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(45);
const YOUTUBE_HOSTS: &[&str] =
    &["youtube.com", "www.youtube.com", "m.youtube.com", "music.youtube.com", "youtu.be", "www.youtu.be"];
const STREAM_USER_AGENT: &str = concat!("zwifty-bot/", env!("CARGO_PKG_VERSION"));
/// While the bot speaks a reminder, music plays at this part of its volume.
const VOLUME_UNDER_SPEECH: f32 = 0.05;
/// No reminder is this long; one that still runs after it is cut off.
const SPEECH_LIMIT: Duration = Duration::from_secs(60);

// ---- Helper programs ----------------------------------------------------------------------------

#[derive(Debug)]
pub struct Tools {
    pub ytdlp: String,
    pub ffmpeg: String,
    /// yt-dlp needs a JavaScript runtime for YouTube and only looks for `deno` by itself.
    /// When deno is missing but another runtime is installed, it is named here.
    pub js_runtime: Option<String>,
    /// The gate (`crate::gate`) that radio streams are fetched through. Without it no stream
    /// is played.
    pub stream_gate: Option<std::net::SocketAddr>,
}

impl Tools {
    pub fn detect(config: &Config) -> Self {
        let js_runtime = if runs("deno", "--version") {
            None
        } else {
            ["node", "bun"].into_iter().find(|name| runs(name, "--version")).map(str::to_owned)
        };
        Self { ytdlp: config.ytdlp_path.clone(), ffmpeg: config.ffmpeg_path.clone(), js_runtime, stream_gate: None }
    }

    /// Plain-language problems with the helper programs, for the log at startup.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if !runs(&self.ffmpeg, "-version") {
            problems.push(format!("`{}` does not run: music and radio cannot play. Install ffmpeg.", self.ffmpeg));
        }
        if !runs(&self.ytdlp, "--version") {
            problems.push(format!("`{}` does not run: YouTube cannot play. Install yt-dlp.", self.ytdlp));
        }
        if let Some(problem) = crate::confine::problem() {
            problems.push(format!("radio cannot play: {problem}."));
        }
        if self.js_runtime.is_none() && !runs("deno", "--version") {
            problems.push("no JavaScript runtime (deno, node or bun): yt-dlp may miss YouTube formats.".to_owned());
        }
        problems
    }

    fn ytdlp_command(&self) -> Command {
        let mut command = Command::new(&self.ytdlp);
        // yt-dlp knows a thousand sites and can fetch any web page. Here it reads YouTube only.
        command.args(["--use-extractors", "youtube.*"]);
        if let Some(runtime) = &self.js_runtime {
            command.args(["--js-runtimes", runtime]);
        }
        command
    }
}

fn runs(program: &str, version_flag: &str) -> bool {
    Command::new(program)
        .arg(version_flag)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

// ---- What a member asked for ----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayRequest {
    /// A YouTube address.
    Url(String),
    /// Words to search YouTube for.
    Search(String),
}

impl PlayRequest {
    /// Reads what was typed after `play`. Links are accepted only when they point at YouTube, so
    /// the bot cannot be sent to fetch other addresses.
    pub fn parse(input: &str) -> Result<Self> {
        let text = input.trim();
        if text.is_empty() {
            bail!("Give me a YouTube link or the name of a song.");
        }
        let lower = text.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            let url = reqwest::Url::parse(text).map_err(|_| anyhow!("That link does not look right."))?;
            if !is_youtube(&url) {
                bail!("Only YouTube links work for now. For radio, use `{} radio play`.", crate::commands::PREFIX);
            }
            let plain = plain_youtube_address(&url).context("That YouTube link is not a video or a playlist.")?;
            return Ok(Self::Url(plain));
        }
        Ok(Self::Search(text.chars().take(200).collect()))
    }

    /// The argument handed to yt-dlp.
    fn target(&self) -> String {
        match self {
            Self::Url(url) => url.clone(),
            Self::Search(words) => format!("ytsearch1:{words}"),
        }
    }
}

fn is_youtube(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    matches!(url.scheme(), "http" | "https") && YOUTUBE_HOSTS.contains(&host.as_str())
}

/// A video or playlist ID: letters, digits, `-` and `_` only.
fn is_youtube_id(text: &str) -> bool {
    (1..=64).contains(&text.len()) && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The video or playlist a YouTube link names, written out again from its IDs alone. Whatever
/// else the link carried (a port, a user name, other parameters, a fragment) never reaches
/// yt-dlp. `None` for YouTube pages that are neither, such as a channel.
fn plain_youtube_address(url: &reqwest::Url) -> Option<String> {
    let parameter = |name: &str| {
        url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned()).filter(|id| is_youtube_id(id))
    };
    let path: Vec<&str> = url.path_segments().map(|parts| parts.filter(|part| !part.is_empty()).collect()).unwrap_or_default();
    let short_link = url.host_str().is_some_and(|host| host.to_ascii_lowercase().ends_with("youtu.be"));
    let video = match path.as_slice() {
        [id, ..] if short_link => Some((*id).to_owned()).filter(|id| is_youtube_id(id)),
        ["watch", ..] => parameter("v"),
        ["shorts" | "live" | "embed" | "v", id, ..] => Some((*id).to_owned()).filter(|id| is_youtube_id(id)),
        _ => None,
    };
    match (video, parameter("list")) {
        (Some(video), Some(list)) => Some(format!("https://www.youtube.com/watch?v={video}&list={list}")),
        (Some(video), None) => Some(format!("https://www.youtube.com/watch?v={video}")),
        (None, Some(list)) => Some(format!("https://www.youtube.com/playlist?list={list}")),
        (None, None) => None,
    }
}

// ---- Tracks -------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct TrackInfo {
    pub title: String,
    /// The page to open (YouTube watch page, or the station's homepage).
    pub url: String,
    pub duration: Option<Duration>,
    pub author: Option<String>,
    pub thumbnail: Option<String>,
    pub live: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    YouTube,
    Radio,
}

/// Attached to every track handed to songbird, so commands can describe what is playing.
#[derive(Debug, Clone)]
pub struct TrackMeta {
    pub info: TrackInfo,
    pub kind: Kind,
    pub requester: serenity::UserId,
}

#[derive(Deserialize)]
struct YtdlpEntry {
    id: Option<String>,
    title: Option<String>,
    url: Option<String>,
    webpage_url: Option<String>,
    duration: Option<f64>,
    channel: Option<String>,
    uploader: Option<String>,
    is_live: Option<bool>,
    live_status: Option<String>,
}

/// Turns yt-dlp's `-j` output (one JSON object per line) into tracks. Lines that are not a usable
/// video are skipped.
fn parse_ytdlp_output(stdout: &str) -> Vec<TrackInfo> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<YtdlpEntry>(line.trim()).ok())
        .filter_map(|entry| {
            // Only YouTube pages are queued, whatever yt-dlp answers with.
            let url = entry.webpage_url.or(entry.url).filter(|u| reqwest::Url::parse(u).is_ok_and(|u| is_youtube(&u)))?;
            let live = entry.is_live.unwrap_or(false) || entry.live_status.as_deref() == Some("is_live");
            let thumbnail = entry
                .id
                .filter(|id| id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                .map(|id| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"));
            Some(TrackInfo {
                title: entry.title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Untitled".to_owned()),
                url,
                duration: entry.duration.filter(|d| d.is_finite() && *d > 0.0 && !live).map(Duration::from_secs_f64),
                author: entry.channel.or(entry.uploader).filter(|a| !a.trim().is_empty()),
                thumbnail,
                live,
            })
        })
        .collect()
}

/// The reason yt-dlp gave for failing, without its prefixes.
fn ytdlp_reason(stderr: &str) -> String {
    let line = stderr.lines().rev().find(|l| l.starts_with("ERROR:")).unwrap_or("").trim_start_matches("ERROR:").trim();
    // "[youtube] abc123: Video unavailable" reads better as "Video unavailable".
    let reason = match line.split_once("] ") {
        Some((_, rest)) => rest.split_once(": ").map_or(rest, |(_, tail)| tail),
        None => line,
    };
    let reason: String = reason.chars().take(200).collect();
    if reason.is_empty() { "YouTube gave no answer.".to_owned() } else { reason }
}

/// Asks yt-dlp what a request points to: one video, the first search hit, or a playlist's entries.
pub async fn lookup(tools: &Tools, request: &PlayRequest) -> Result<Vec<TrackInfo>> {
    let mut command = tokio::process::Command::from(tools.ytdlp_command());
    command
        .args(["-j", "--flat-playlist", "--no-playlist", "--no-warnings", "--skip-download"])
        .args(["--playlist-end", &PLAYLIST_LIMIT.to_string()])
        // Everything after `--` is the address or search, never an option.
        .arg("--")
        .arg(request.target())
        .stdin(Stdio::null())
        .kill_on_drop(true);

    let output = tokio::time::timeout(LOOKUP_TIMEOUT, command.output())
        .await
        .map_err(|_| anyhow!("YouTube took too long to answer. Try again."))?
        .with_context(|| format!("could not run `{}`", tools.ytdlp))?;

    let tracks = parse_ytdlp_output(&String::from_utf8_lossy(&output.stdout));
    if tracks.is_empty() {
        if output.status.success() {
            bail!("Nothing found for that.");
        }
        bail!("YouTube: {}", ytdlp_reason(&String::from_utf8_lossy(&output.stderr)));
    }
    Ok(tracks)
}

// ---- Audio sources ------------------------------------------------------------------------------

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u32 = 2;
/// One sample (a 4-byte float) for each channel.
const FRAME_BYTES: usize = 4 * CHANNELS as usize;
/// 20 ms of sound: what the voice driver sends at a time.
const BLOCK_BYTES: usize = SAMPLE_RATE as usize / 50 * FRAME_BYTES;
/// About five seconds of sound waits in memory between ffmpeg and the voice driver.
const BUFFERED_BLOCKS: usize = 250;
/// A source that has sent no sound after this long counts as failed.
const FIRST_SOUND_TIMEOUT: Duration = Duration::from_secs(45);
/// How long a read waits for sound before it hands out silence instead.
const UNDERRUN_WAIT: Duration = Duration::from_millis(2);

/// Helper processes whose last member writes the audio. Dropping it stops all of them.
///
/// The voice driver mixes every 20 ms on a thread it shares between servers, so a read here must
/// never hang on a slow network. Sound is therefore pulled from the pipe by a thread of its own,
/// and when none is ready a read returns silence: a hiccup is heard as a short gap, and commands
/// like `stop` keep working through it.
struct Pipeline {
    children: Vec<Child>,
    /// Behind a mutex only because songbird wants sources to be `Sync`; it is never contended.
    blocks: Mutex<Receiver<Vec<u8>>>,
    /// The block being handed out, and how much of it has gone.
    current: Vec<u8>,
    offset: usize,
    /// Silent bytes handed out past the last whole frame. Real sound may only follow whole
    /// frames, or left and right would swap and samples would be cut in half.
    filler: usize,
}

impl Pipeline {
    /// Starts reading the last child's output and waits until the first sound arrives, so a
    /// source that cannot play fails here and not as a silent track.
    fn start(mut children: Vec<Child>) -> io::Result<Self> {
        let output = children.last_mut().and_then(|child| child.stdout.take());
        let (sender, blocks) = sync_channel::<Vec<u8>>(BUFFERED_BLOCKS);
        // Built first: from here on, an early return stops the helper processes.
        let mut pipeline =
            Self { children, blocks: Mutex::new(blocks), current: Vec::new(), offset: 0, filler: 0 };
        let Some(mut output) = output else {
            return Err(io::Error::other("the audio helper has no output pipe"));
        };

        thread::Builder::new().name("audio-reader".to_owned()).spawn(move || {
            loop {
                // Whole blocks only, so every block starts and ends on a frame.
                let mut block = vec![0u8; BLOCK_BYTES];
                let mut filled = 0;
                while filled < BLOCK_BYTES {
                    match output.read(&mut block[filled..]) {
                        Ok(0) => break,
                        Ok(read) => filled += read,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let ended = filled < BLOCK_BYTES;
                block.truncate(filled - filled % FRAME_BYTES);
                // A failed send means the track is gone: nobody is listening any more.
                if !block.is_empty() && sender.send(block).is_err() {
                    return;
                }
                if ended {
                    return;
                }
            }
        })?;

        match pipeline.next_block(FIRST_SOUND_TIMEOUT) {
            Ok(first) => {
                pipeline.current = first;
                Ok(pipeline)
            }
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("the source sent no sound")),
            Err(RecvTimeoutError::Timeout) => Err(io::Error::other("the source took too long to send sound")),
        }
    }

    fn next_block(&mut self, wait: Duration) -> Result<Vec<u8>, RecvTimeoutError> {
        self.blocks.get_mut().unwrap_or_else(|p| p.into_inner()).recv_timeout(wait)
    }

    fn silence(&mut self, buffer: &mut [u8], most: usize) -> usize {
        let count = buffer.len().min(most);
        buffer[..count].fill(0);
        self.filler = (self.filler + count) % FRAME_BYTES;
        count
    }

    fn into_stream(self) -> AudioStream<Box<dyn MediaSource>> {
        AudioStream { input: Box::new(RawAdapter::new(ReadOnlySource::new(self), SAMPLE_RATE, CHANNELS)) }
    }
}

impl Read for Pipeline {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.offset == self.current.len() {
            match self.next_block(UNDERRUN_WAIT) {
                Ok(block) => {
                    self.current = block;
                    self.offset = 0;
                }
                // The helper finished and everything it sent has been read: the track is over.
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
                Err(RecvTimeoutError::Timeout) => return Ok(self.silence(buffer, BLOCK_BYTES)),
            }
        }
        if self.filler != 0 {
            return Ok(self.silence(buffer, FRAME_BYTES - self.filler));
        }
        let count = buffer.len().min(self.current.len() - self.offset);
        buffer[..count].copy_from_slice(&self.current[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        end_processes(&mut self.children);
    }
}

fn end_processes(children: &mut [Child]) {
    for child in children.iter_mut() {
        let _ = child.kill();
    }
    for child in children.iter_mut() {
        let _ = child.wait();
    }
}

/// ffmpeg that writes raw 48 kHz stereo float samples to its standard output. Its error
/// messages go to the bot's own log.
fn ffmpeg_to_pcm(tools: &Tools, input_args: &[&str], stdin: Stdio) -> io::Result<Child> {
    as_decoder(Command::new(&tools.ffmpeg), input_args).stdin(stdin).spawn()
}

/// Gives a command that starts ffmpeg the arguments that make it decode `input_args` to raw
/// sound on its standard output.
fn as_decoder(mut command: Command, input_args: &[&str]) -> Command {
    command
        .args(["-nostdin", "-hide_banner", "-loglevel", "error"])
        .args(input_args)
        .args(["-vn", "-f", "f32le", "-ar", "48000", "-ac", "2", "-c:a", "pcm_f32le", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    command
}

fn open_youtube(tools: &Tools, url: &str) -> io::Result<Pipeline> {
    let mut downloader = tools
        .ytdlp_command()
        .args(["-q", "--no-warnings", "--no-playlist", "-f", "ba/b", "-o", "-", "--", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let download = downloader.stdout.take().expect("stdout was piped");
    match ffmpeg_to_pcm(tools, &["-i", "pipe:0"], Stdio::from(download)) {
        Ok(decoder) => Pipeline::start(vec![downloader, decoder]),
        Err(error) => {
            end_processes(&mut [downloader]);
            Err(error)
        }
    }
}

/// Plays a web stream. Every connection ffmpeg makes for it (the stream, a redirect, a
/// reconnect, the parts a playlist names) goes through the gate, which lets only public
/// addresses pass. ffmpeg takes its proxy from the environment, for https too, and the system
/// lets it connect to nothing but the gate (`crate::confine`).
fn open_stream(tools: &Tools, url: &str) -> io::Result<Pipeline> {
    let gate = tools.stream_gate.ok_or_else(|| io::Error::other("the gate for radio streams is not open"))?;
    let input_args = [
        "-user_agent",
        STREAM_USER_AGENT,
        // A live stream that drops is picked up again instead of ending the track.
        "-reconnect",
        "1",
        "-reconnect_streamed",
        "1",
        "-reconnect_delay_max",
        "5",
        // A connection that goes silent for 15 seconds is given up, not waited on for ever.
        "-rw_timeout",
        "15000000",
        // A station's playlist may only point at web addresses, never at local files.
        // `httpproxy` is how https reaches the gate.
        "-protocol_whitelist",
        "http,https,tcp,tls,crypto,httpproxy",
        "-i",
        url,
    ];
    let mut command = as_decoder(crate::confine::command(&tools.ffmpeg, gate)?, &input_args);
    // Nothing in the environment may send a connection around the gate.
    command.env("http_proxy", format!("http://{gate}")).env_remove("no_proxy").env_remove("NO_PROXY").stdin(Stdio::null());
    Pipeline::start(vec![command.spawn()?])
}

/// A sound file that is part of the program (a spoken reminder), handed to ffmpeg on its
/// standard input.
fn open_clip(tools: &Tools, sound: &'static [u8]) -> io::Result<Pipeline> {
    let mut decoder = ffmpeg_to_pcm(tools, &["-i", "pipe:0"], Stdio::piped())?;
    let mut input = decoder.stdin.take().expect("stdin was piped");
    // Written from a thread of its own: ffmpeg reads only as fast as the sound is played.
    // When the write ends, `input` is dropped and ffmpeg sees the end of the file.
    let writer = thread::Builder::new().name("clip-writer".to_owned()).spawn(move || {
        let _ = input.write_all(sound);
    });
    match writer {
        Ok(_) => Pipeline::start(vec![decoder]),
        Err(error) => {
            end_processes(&mut [decoder]);
            Err(error)
        }
    }
}

enum Origin {
    /// The watch page.
    YouTube(String),
    /// The stream address.
    Radio(String),
    Clip(&'static [u8]),
}

/// A track songbird can start (and start again) when its turn comes. Nothing runs before that,
/// so a long queue costs nothing.
pub struct Source {
    tools: Arc<Tools>,
    origin: Origin,
    duration: Option<Duration>,
}

impl Source {
    pub fn youtube(tools: Arc<Tools>, info: &TrackInfo) -> Self {
        Self { tools, origin: Origin::YouTube(info.url.clone()), duration: info.duration }
    }

    pub fn radio(tools: Arc<Tools>, stream_url: &str) -> Self {
        Self { tools, origin: Origin::Radio(stream_url.to_owned()), duration: None }
    }

    /// A sound file built into the program.
    pub fn clip(tools: Arc<Tools>, sound: &'static [u8]) -> Self {
        Self { tools, origin: Origin::Clip(sound), duration: None }
    }

    fn open(&self) -> io::Result<Pipeline> {
        match &self.origin {
            Origin::YouTube(page) => open_youtube(&self.tools, page),
            Origin::Radio(stream) => open_stream(&self.tools, stream),
            Origin::Clip(sound) => open_clip(&self.tools, sound),
        }
    }
}

#[async_trait]
impl Compose for Source {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        self.open().map(Pipeline::into_stream).map_err(|error| AudioStreamError::Fail(Box::new(error)))
    }

    async fn create_async(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        self.create()
    }

    fn should_create_async(&self) -> bool {
        false
    }

    /// The queue reads the length from here to start the next track a few seconds early.
    async fn aux_metadata(&mut self) -> Result<AuxMetadata, AudioStreamError> {
        Ok(AuxMetadata { duration: self.duration, ..Default::default() })
    }
}

// ---- Per-server player ----------------------------------------------------------------------------

/// Who asked for a track, and how loud this server plays (1.0 = normal).
#[derive(Debug, Clone, Copy)]
pub struct Asked {
    pub by: serenity::UserId,
    pub volume: f32,
}

#[derive(Default)]
struct GuildPlayer {
    radio: Option<TrackHandle>,
    /// Where the last music command was used; problems are reported there.
    text_channel: Option<serenity::ChannelId>,
}

pub struct Audio {
    pub tools: Arc<Tools>,
    pub songbird: Arc<Songbird>,
    players: Mutex<HashMap<serenity::GuildId, GuildPlayer>>,
}

pub type SharedCall = Arc<tokio::sync::Mutex<Call>>;

fn bot_channel(call: &Call) -> Option<serenity::ChannelId> {
    call.current_channel().map(|channel| serenity::ChannelId::new(channel.0.get()))
}

async fn is_running(handle: &TrackHandle) -> bool {
    matches!(handle.get_info().await, Ok(state) if !state.playing.is_done())
}

impl Audio {
    pub fn new(tools: Arc<Tools>, songbird: Arc<Songbird>) -> Self {
        Self { tools, songbird, players: Mutex::new(HashMap::new()) }
    }

    fn with_player<T>(&self, guild: serenity::GuildId, f: impl FnOnce(&mut GuildPlayer) -> T) -> T {
        let mut players = self.players.lock().unwrap_or_else(|p| p.into_inner());
        f(players.entry(guild).or_default())
    }

    /// The radio station playing in this server, if one is.
    pub async fn radio(&self, guild: serenity::GuildId) -> Option<TrackHandle> {
        let handle = self.with_player(guild, |p| p.radio.clone())?;
        if is_running(&handle).await {
            Some(handle)
        } else {
            self.with_player(guild, |p| p.radio = None);
            None
        }
    }

    pub fn stop_radio(&self, guild: serenity::GuildId) -> bool {
        match self.with_player(guild, |p| p.radio.take()) {
            Some(handle) => handle.stop().is_ok(),
            None => false,
        }
    }

    pub async fn is_playing(&self, guild: serenity::GuildId, call: &SharedCall) -> bool {
        !call.lock().await.queue().is_empty() || self.radio(guild).await.is_some()
    }

    /// Joins the member's voice channel, or returns the call when the bot is already there.
    /// `text_channel` is where the command was used; later problems are reported there.
    pub async fn join(
        &self,
        ctx: &serenity::Context,
        guild: serenity::GuildId,
        user: serenity::UserId,
        text_channel: serenity::ChannelId,
    ) -> Result<SharedCall> {
        let wanted = voice_channel_of(ctx, guild, user).context("Join a voice channel first.")?;
        self.with_player(guild, |p| p.text_channel = Some(text_channel));

        if let Some(call) = self.songbird.get(guild) {
            let current = bot_channel(&*call.lock().await);
            match current {
                Some(channel) if channel == wanted => return Ok(call),
                Some(channel) => {
                    let has_listeners = listeners(ctx, guild, channel) > 0;
                    if has_listeners && self.is_playing(guild, &call).await {
                        bail!("I am playing in <#{channel}> right now. Join me there, or wait until it is free.");
                    }
                }
                None => {}
            }
        }

        self.connect(guild, wanted).await
    }

    /// Goes to a voice channel: joins it, or moves there from another one. The bot then stays
    /// until it is told to leave; it never leaves a channel by itself.
    async fn connect(&self, guild: serenity::GuildId, channel: serenity::ChannelId) -> Result<SharedCall> {
        match self.songbird.join(guild, channel).await {
            Ok(call) => {
                // The bot only sends audio: tell Discord it does not listen.
                if let Err(error) = call.lock().await.deafen(true).await {
                    tracing::debug!(%error, "could not self-deafen");
                }
                Ok(call)
            }
            Err(error) => {
                tracing::warn!(%guild, %channel, %error, "could not join voice");
                let _ = self.songbird.remove(guild).await;
                bail!("I could not join <#{channel}>. Check that I may Connect and Speak there.");
            }
        }
    }

    /// Says a short sound file to the people in voice. Returns `false` when nobody is in a
    /// voice channel the bot may speak in.
    ///
    /// The bot speaks where it already is when someone listens there. Otherwise it visits the
    /// voice channel with the most people, and afterwards goes back to where it was, or leaves
    /// when it was in no channel before. Music keeps playing very quietly under the words;
    /// `volume` gives the server's normal volume (1.0 = normal) and is asked again afterwards,
    /// in case it was changed meanwhile.
    pub async fn announce(
        &self,
        ctx: &serenity::Context,
        guild: serenity::GuildId,
        sound: &'static [u8],
        volume: &(dyn Fn() -> f32 + Sync),
    ) -> Result<bool> {
        let existing = self.songbird.get(guild);
        let home = match &existing {
            Some(call) => bot_channel(&*call.lock().await),
            None => None,
        };
        let target = match home {
            Some(channel) if listeners(ctx, guild, channel) > 0 => channel,
            _ => match busiest_voice_channel(ctx, guild) {
                Some(channel) => channel,
                None => return Ok(false),
            },
        };
        let call = match existing {
            Some(call) if home == Some(target) => call,
            _ => self.connect(guild, target).await?,
        };

        self.set_volume(guild, &call, volume() * VOLUME_UNDER_SPEECH).await;
        let speech = call.lock().await.play(Track::new(Input::Lazy(Box::new(Source::clip(self.tools.clone(), sound)))));
        watch_for_failure(&speech, &ctx.http, None, "spoken reminder".to_owned());
        let started = tokio::time::Instant::now();
        while is_running(&speech).await {
            if started.elapsed() > SPEECH_LIMIT {
                let _ = speech.stop();
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        self.set_volume(guild, &call, volume()).await;

        match home {
            // It came only for this, and nobody asked it to play something meanwhile.
            None if !self.is_playing(guild, &call).await => self.leave(guild).await,
            Some(channel) if channel != target => {
                if let Err(error) = self.connect(guild, channel).await {
                    tracing::info!(%guild, %channel, error = format!("{error:#}"), "could not go back after a reminder");
                }
            }
            _ => {}
        }
        Ok(true)
    }

    /// The call to control. The member must sit in the bot's voice channel, so nobody outside
    /// can skip or stop what others are listening to.
    pub async fn controls(
        &self,
        ctx: &serenity::Context,
        guild: serenity::GuildId,
        user: serenity::UserId,
        text_channel: serenity::ChannelId,
    ) -> Result<SharedCall> {
        let call = self.songbird.get(guild).context("I am not in a voice channel.")?;
        let channel = bot_channel(&*call.lock().await).context("I am not in a voice channel.")?;
        if voice_channel_of(ctx, guild, user) != Some(channel) {
            bail!("Join <#{channel}> to control the player.");
        }
        self.with_player(guild, |p| p.text_channel = Some(text_channel));
        Ok(call)
    }

    /// Adds YouTube tracks to the end of the queue. A playing radio station makes way for them.
    /// Returns the queue position (1 = playing now) of the first added track.
    pub async fn enqueue(
        &self,
        http: &Arc<serenity::Http>,
        guild: serenity::GuildId,
        call: &SharedCall,
        tracks: Vec<TrackInfo>,
        asked: Asked,
    ) -> usize {
        self.stop_radio(guild);
        let report_to = self.with_player(guild, |p| p.text_channel);
        let mut call = call.lock().await;
        let first_position = call.queue().len() + 1;
        for info in tracks {
            let source = Source::youtube(self.tools.clone(), &info);
            let title = info.title.clone();
            let meta = TrackMeta { info, kind: Kind::YouTube, requester: asked.by };
            let track = Track::new_with_data(Input::Lazy(Box::new(source)), Arc::new(meta)).volume(asked.volume);
            let handle = call.enqueue(track).await;
            watch_for_failure(&handle, http, report_to, title);
        }
        first_position
    }

    /// Plays a radio stream now, in place of whatever was playing.
    pub async fn play_radio(
        &self,
        http: &Arc<serenity::Http>,
        guild: serenity::GuildId,
        call: &SharedCall,
        info: TrackInfo,
        stream_url: &str,
        asked: Asked,
    ) {
        self.stop_radio(guild);
        let report_to = self.with_player(guild, |p| p.text_channel);
        let source = Source::radio(self.tools.clone(), stream_url);
        let title = info.title.clone();
        let meta = TrackMeta { info, kind: Kind::Radio, requester: asked.by };
        let track = Track::new_with_data(Input::Lazy(Box::new(source)), Arc::new(meta)).volume(asked.volume);
        let handle = {
            let mut call = call.lock().await;
            call.queue().stop();
            call.play(track)
        };
        watch_for_failure(&handle, http, report_to, title);
        self.with_player(guild, |p| p.radio = Some(handle));
    }

    /// Stops everything in this server. Returns whether anything was playing.
    pub async fn stop_all(&self, guild: serenity::GuildId, call: &SharedCall) -> bool {
        let had_radio = self.stop_radio(guild);
        let call = call.lock().await;
        let had_queue = !call.queue().is_empty();
        call.queue().stop();
        had_radio || had_queue
    }

    pub async fn leave(&self, guild: serenity::GuildId) {
        if let Some(call) = self.songbird.get(guild) {
            self.stop_all(guild, &call).await;
        }
        if let Err(error) = self.songbird.remove(guild).await {
            tracing::debug!(%guild, %error, "leaving voice");
        }
        self.players.lock().unwrap_or_else(|p| p.into_inner()).remove(&guild);
    }

    /// Applies a volume (1.0 = normal) to everything playing or waiting in this server.
    pub async fn set_volume(&self, guild: serenity::GuildId, call: &SharedCall, volume: f32) {
        if let Some(radio) = self.radio(guild).await {
            let _ = radio.set_volume(volume);
        }
        for handle in call.lock().await.queue().current_queue() {
            let _ = handle.set_volume(volume);
        }
    }
}

/// The voice channel a member sits in, from the gateway cache.
fn voice_channel_of(
    ctx: &serenity::Context,
    guild: serenity::GuildId,
    user: serenity::UserId,
) -> Option<serenity::ChannelId> {
    ctx.cache.guild(guild)?.voice_states.get(&user)?.channel_id
}

/// People (not bots) in a voice channel.
fn listeners(ctx: &serenity::Context, guild: serenity::GuildId, channel: serenity::ChannelId) -> usize {
    let me = ctx.cache.current_user().id;
    let Some(guild) = ctx.cache.guild(guild) else { return 0 };
    guild
        .voice_states
        .values()
        .filter(|state| state.channel_id == Some(channel) && state.user_id != me)
        .filter(|state| !state.member.as_ref().is_some_and(|member| member.user.bot))
        .count()
}

/// The voice channel with the most people in it, among those the bot may speak in. Stage
/// channels and the server's AFK channel do not count.
fn busiest_voice_channel(ctx: &serenity::Context, guild: serenity::GuildId) -> Option<serenity::ChannelId> {
    let me = ctx.cache.current_user().id;
    let guild = ctx.cache.guild(guild)?;
    let afk = guild.afk_metadata.as_ref().map(|afk| afk.afk_channel_id);
    let needed = serenity::Permissions::VIEW_CHANNEL | serenity::Permissions::CONNECT | serenity::Permissions::SPEAK;
    let myself = guild.members.get(&me);

    let mut people: HashMap<serenity::ChannelId, usize> = HashMap::new();
    for state in guild.voice_states.values() {
        let is_bot = state.user_id == me || state.member.as_ref().is_some_and(|member| member.user.bot);
        if let (Some(channel), false) = (state.channel_id, is_bot) {
            *people.entry(channel).or_default() += 1;
        }
    }
    people
        .into_iter()
        .filter(|(id, _)| Some(*id) != afk)
        .filter(|(id, _)| {
            guild.channels.get(id).is_some_and(|channel| {
                channel.kind == serenity::ChannelType::Voice
                    // When the bot's own roles are not known, try: joining says whether it may.
                    && myself.is_none_or(|member| guild.user_permissions_in(channel, member).contains(needed))
            })
        })
        // Most people first; between equals the same channel every time.
        .max_by_key(|(id, count)| (*count, std::cmp::Reverse(id.get())))
        .map(|(id, _)| id)
}

/// Tells the text channel when a track could not be played, instead of failing in silence.
struct FailureReporter {
    http: Arc<serenity::Http>,
    channel: Option<serenity::ChannelId>,
    title: String,
}

#[async_trait]
impl EventHandler for FailureReporter {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        if let EventContext::Track(tracks) = ctx {
            for (state, _) in *tracks {
                tracing::warn!(title = %self.title, state = ?state.playing, "track failed");
            }
        }
        if let Some(channel) = self.channel {
            let text = format!("Could not play **{}**. Skipping it.", crate::text::clean(&self.title, 100));
            let _ = channel.say(&self.http, text).await;
        }
        None
    }
}

fn watch_for_failure(
    handle: &TrackHandle,
    http: &Arc<serenity::Http>,
    channel: Option<serenity::ChannelId>,
    title: String,
) {
    let reporter = FailureReporter { http: http.clone(), channel, title };
    let _ = handle.add_event(Event::Track(TrackEvent::Error), reporter);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_links_are_accepted() {
        for link in [
            "https://www.youtube.com/watch?v=jNQXAC9IVRw",
            "https://youtu.be/jNQXAC9IVRw?t=3",
            "https://music.youtube.com/watch?v=jNQXAC9IVRw",
            "  HTTPS://WWW.YOUTUBE.COM/playlist?list=PL123  ",
        ] {
            assert!(matches!(PlayRequest::parse(link), Ok(PlayRequest::Url(_))), "{link}");
        }
    }

    #[test]
    fn a_youtube_link_is_rewritten_from_its_ids_alone() {
        let plain = |link: &str| PlayRequest::parse(link).map(|request| request.target()).map_err(|e| e.to_string());
        let video = Ok("https://www.youtube.com/watch?v=jNQXAC9IVRw".to_owned());
        assert_eq!(plain("https://youtu.be/jNQXAC9IVRw?t=3"), video);
        assert_eq!(plain("http://music.youtube.com/watch?v=jNQXAC9IVRw&feature=share#x"), video);
        assert_eq!(plain("https://www.youtube.com/shorts/jNQXAC9IVRw"), video);
        assert_eq!(plain("https://www.youtube.com/live/jNQXAC9IVRw?si=abc"), video);
        // A port, a user name and stray parameters are dropped.
        assert_eq!(plain("https://user:secret@www.youtube.com:8443/watch?v=jNQXAC9IVRw&next=http://10.0.0.1/"), video);
        assert_eq!(
            plain("https://www.youtube.com/watch?v=jNQXAC9IVRw&list=PL123"),
            Ok("https://www.youtube.com/watch?v=jNQXAC9IVRw&list=PL123".to_owned())
        );
        assert_eq!(plain("https://youtube.com/playlist?list=PL123"), Ok("https://www.youtube.com/playlist?list=PL123".to_owned()));

        for not_a_video in [
            "https://www.youtube.com/@somechannel",
            "https://www.youtube.com/redirect?q=http://10.0.0.1/",
            "https://www.youtube.com/watch?v=../../etc",
            "https://www.youtube.com/",
        ] {
            assert_eq!(plain(not_a_video), Err("That YouTube link is not a video or a playlist.".to_owned()), "{not_a_video}");
        }
    }

    #[test]
    fn only_youtube_pages_are_queued_from_what_yt_dlp_answers() {
        let out = concat!(
            r#"{"id":"jNQXAC9IVRw","title":"Me at the zoo","webpage_url":"https://www.youtube.com/watch?v=jNQXAC9IVRw"}"#,
            "\n",
            r#"{"id":"x","title":"Elsewhere","webpage_url":"http://10.0.0.1/internal"}"#,
            "\n",
            r#"{"id":"y","title":"Lookalike","url":"https://youtube.com.example.org/watch?v=y"}"#,
        );
        let tracks = parse_ytdlp_output(out);
        assert_eq!(tracks.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["Me at the zoo"]);
    }

    #[test]
    fn other_links_are_refused() {
        for link in [
            "https://example.org/song.mp3",
            "http://127.0.0.1:8766/api",
            "https://youtube.com.example.org/watch?v=x",
            "https://notyoutube.com/watch?v=x",
            "https://",
        ] {
            assert!(PlayRequest::parse(link).is_err(), "{link}");
        }
        assert!(PlayRequest::parse("   ").is_err());
    }

    #[test]
    fn plain_words_become_a_one_result_search() {
        let request = PlayRequest::parse("  never gonna give you up ").unwrap();
        assert_eq!(request, PlayRequest::Search("never gonna give you up".to_owned()));
        assert_eq!(request.target(), "ytsearch1:never gonna give you up");
        // Text that looks like an option stays one search argument after `--`.
        assert_eq!(PlayRequest::parse("--exec rm").unwrap().target(), "ytsearch1:--exec rm");
        // Very long text is cut.
        let long = PlayRequest::parse(&"x".repeat(500)).unwrap();
        assert_eq!(long.target().len(), "ytsearch1:".len() + 200);
    }

    #[test]
    fn reads_a_video_and_a_playlist_entry() {
        let out = concat!(
            r#"{"_type":"video","id":"jNQXAC9IVRw","title":"Me at the zoo","webpage_url":"https://www.youtube.com/watch?v=jNQXAC9IVRw","duration":19,"channel":"jawed","is_live":false,"live_status":"not_live"}"#,
            "\n",
            r#"{"_type":"url","id":"0VH1Lim8gL8","title":"Lecture","url":"https://www.youtube.com/watch?v=0VH1Lim8gL8","duration":5261.0,"uploader":"Someone","live_status":null}"#,
            "\nnot json\n",
            r#"{"_type":"url","id":"x","title":"No address"}"#,
        );
        let tracks = parse_ytdlp_output(out);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "Me at the zoo");
        assert_eq!(tracks[0].duration, Some(Duration::from_secs(19)));
        assert_eq!(tracks[0].author.as_deref(), Some("jawed"));
        assert_eq!(tracks[0].thumbnail.as_deref(), Some("https://i.ytimg.com/vi/jNQXAC9IVRw/hqdefault.jpg"));
        assert_eq!(tracks[1].url, "https://www.youtube.com/watch?v=0VH1Lim8gL8");
        assert_eq!(tracks[1].author.as_deref(), Some("Someone"));
    }

    #[test]
    fn a_live_stream_has_no_length() {
        let out = r#"{"id":"rFZHOHl-L8A","title":"lofi","webpage_url":"https://www.youtube.com/watch?v=rFZHOHl-L8A","duration":null,"is_live":true}"#;
        let tracks = parse_ytdlp_output(out);
        assert!(tracks[0].live);
        assert_eq!(tracks[0].duration, None);
    }

    #[test]
    fn the_reason_for_a_failure_is_short_and_plain() {
        let stderr = "WARNING: something\nERROR: [youtube] abc123: Video unavailable. This video is private\n";
        assert_eq!(ytdlp_reason(stderr), "Video unavailable. This video is private");
        assert_eq!(ytdlp_reason("ERROR: Unsupported URL"), "Unsupported URL");
        assert_eq!(ytdlp_reason(""), "YouTube gave no answer.");
    }

    /// Reads a source the way the voice driver does and counts the decoded sound.
    fn decode_seconds(pipeline: Pipeline, stop_after: f64) -> f64 {
        use songbird::input::{
            codecs::{get_codec_registry, get_probe},
            core::{codecs::DecoderOptions, formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint},
        };
        let stream = MediaSourceStream::new(pipeline.into_stream().input, Default::default());
        let probed = get_probe()
            .format(&Hint::new(), stream, &FormatOptions::default(), &MetadataOptions::default())
            .expect("songbird recognises the stream");
        let mut format = probed.format;
        let track = format.default_track().expect("one audio track").clone();
        let rate = f64::from(track.codec_params.sample_rate.expect("a sample rate"));
        let mut decoder = get_codec_registry().make(&track.codec_params, &DecoderOptions::default()).unwrap();
        let mut frames = 0usize;
        while let Ok(packet) = format.next_packet() {
            frames += decoder.decode(&packet).unwrap().frames();
            if frames as f64 / rate >= stop_after {
                break;
            }
        }
        frames as f64 / rate
    }

    fn real_tools() -> Tools {
        let config = Config {
            discord_token: String::new(),
            dev_guild_id: None,
            database_path: "unused".into(),
            news: None,
            ytdlp_path: "yt-dlp".to_owned(),
            ffmpeg_path: "ffmpeg".to_owned(),
        };
        Tools::detect(&config)
    }

    /// Live: needs the internet. Run with `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore = "uses the network"]
    async fn live_youtube_search_lookup_and_playback() {
        let tools = real_tools();
        let found = lookup(&tools, &PlayRequest::parse("Me at the zoo jawed").unwrap()).await.unwrap();
        assert_eq!(found.len(), 1);
        println!("search found: {:?}", found[0]);

        let video = lookup(&tools, &PlayRequest::parse("https://www.youtube.com/watch?v=jNQXAC9IVRw").unwrap())
            .await
            .unwrap();
        assert_eq!(video[0].title, "Me at the zoo");
        assert_eq!(video[0].duration, Some(Duration::from_secs(19)));

        let heard = decode_seconds(open_youtube(&tools, &video[0].url).unwrap(), 60.0);
        println!("decoded {heard:.1} s of a 19 s video");
        assert!((17.0..=21.0).contains(&heard), "decoded {heard} s");
    }

    #[tokio::test]
    #[ignore = "uses the network"]
    async fn live_missing_video_gives_a_plain_reason() {
        let request = PlayRequest::parse("https://www.youtube.com/watch?v=00000000000").unwrap();
        let error = lookup(&real_tools(), &request).await.unwrap_err();
        println!("reason: {error}");
        assert!(error.to_string().starts_with("YouTube: "));
    }

    /// The real helper programs, with radio streams going through a gate of their own.
    async fn gated_tools() -> Arc<Tools> {
        let mut tools = real_tools();
        tools.stream_gate = Some(crate::gate::open().await.unwrap());
        Arc::new(tools)
    }

    /// An address on this computer where nothing listens.
    fn shut_gate() -> std::net::SocketAddr {
        "127.0.0.1:9".parse().unwrap()
    }

    async fn stream_seconds(tools: &Arc<Tools>, address: &str, stop_after: f64) -> Result<f64, String> {
        let (tools, address) = (tools.clone(), address.to_owned());
        tokio::task::spawn_blocking(move || {
            open_stream(&tools, &address).map(|pipeline| decode_seconds(pipeline, stop_after)).map_err(|e| e.to_string())
        })
        .await
        .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "uses the network"]
    async fn live_radio_streams_play_plain_and_hls() {
        let tools = gated_tools().await;
        for address in [
            "https://stream.live.vc.bbcmedia.co.uk/bbc_world_service",
            "http://as-hls-ww-live.akamaized.net/pool_87948813/live/ww/bbc_world_service/bbc_world_service.isml/bbc_world_service-audio%3d128000.norewind.m3u8",
        ] {
            let heard = stream_seconds(&tools, address, 4.0).await.unwrap();
            println!("decoded {heard:.1} s from {address}");
            assert!(heard >= 4.0);
        }
    }

    /// Live: plays the address in STREAM_URL through the gate, to look into one station.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "uses the network"]
    async fn live_one_stream() {
        let address = std::env::var("STREAM_URL").expect("STREAM_URL");
        let tools = gated_tools().await;
        for attempt in 1..=3 {
            println!("try {attempt}: {:?}", stream_seconds(&tools, &address, 2.0).await);
        }
    }

    /// A stream is fetched through the gate and by no other way: with the gate shut, a public
    /// station is silent.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "uses the network"]
    async fn live_no_stream_goes_around_the_gate() {
        let mut tools = real_tools();
        tools.stream_gate = Some(shut_gate());
        let tools = Arc::new(tools);
        for address in ["https://stream.live.vc.bbcmedia.co.uk/bbc_world_service", "http://icecast.radiofrance.fr/franceinfo-hifi.aac"] {
            assert_eq!(stream_seconds(&tools, address, 2.0).await, Err("the source sent no sound".to_owned()), "{address}");
        }
    }

    /// A web server on this computer is never played from, whether it is named directly or a
    /// public-looking playlist points at it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stream_on_this_computer_is_not_fetched() {
        use tokio::io::AsyncWriteExt as _;
        let tools = gated_tools().await;
        if !runs(&tools.ffmpeg, "-version") {
            return;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = reached.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                seen.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Type: audio/mpeg\r\n\r\n").await;
            }
        });
        for address in [
            format!("http://127.0.0.1:{port}/live"),
            format!("http://localhost:{port}/live"),
            format!("http://[::1]:{port}/live"),
            // Forms in which ffmpeg connects by itself, without asking the gate. The system
            // refuses the connection.
            format!("tcp://127.0.0.1:{port}"),
            format!("httpproxy://127.0.0.1:{port}/x.ts"),
        ] {
            assert_eq!(stream_seconds(&tools, &address, 1.0).await, Err("the source sent no sound".to_owned()), "{address}");
        }
        assert!(!reached.load(std::sync::atomic::Ordering::SeqCst), "the local server was never connected to");
    }

    /// Live: the most played stations, worldwide and in Bangladesh, still play after their
    /// addresses are checked and followed. Some stations in the directory are simply off air.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "uses the network"]
    async fn live_popular_stations_play_through_the_address_check() {
        use crate::radio::{RadioBrowser, Search, check_public};
        let tools = gated_tools().await;
        let radio = RadioBrowser::new(reqwest::Client::builder().user_agent("zwifty-bot-test").build().unwrap());
        let timeout = Duration::from_secs(10);
        let mut stations = radio.search(Search { limit: 12, ..Default::default() }, timeout).await.unwrap();
        stations.extend(radio.search(Search { country_code: Some("bd"), limit: 12, ..Default::default() }, timeout).await.unwrap());

        let mut played = 0;
        for station in &stations {
            let outcome = match check_public(station.stream_url()).await {
                Err(error) => format!("refused: {error}"),
                Ok(()) => match stream_seconds(&tools, station.stream_url(), 2.0).await {
                    Ok(seconds) if seconds >= 2.0 => {
                        played += 1;
                        "plays".to_owned()
                    }
                    Ok(seconds) => format!("only {seconds:.1} s"),
                    Err(error) => format!("silent: {error}"),
                },
            };
            println!("{} | {} | {outcome}", station.display_name(), station.stream_url());
        }
        println!("{played} of {} play", stations.len());
        assert!(played * 4 >= stations.len() * 3, "most popular stations play");
    }

    /// A playlist may name an address in a form that makes ffmpeg connect by itself
    /// (`httpproxy://…`). Here the gate lets every address pass, so that a playlist can be served
    /// from this computer: ffmpeg fetches it through the gate, and the system stops it from
    /// connecting to the address the playlist names.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_playlist_cannot_send_the_player_around_the_gate() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let mut tools = real_tools();
        if !runs(&tools.ffmpeg, "-version") || crate::confine::problem().is_some() {
            return;
        }
        tools.stream_gate = Some(crate::gate::open_with(|_| true).await.unwrap());
        let tools = Arc::new(tools);

        let inside = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let inside_port = inside.local_addr().unwrap().port();
        let reached_inside = Arc::new(AtomicUsize::new(0));
        let count = reached_inside.clone();
        tokio::spawn(async move {
            while inside.accept().await.is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });

        let playlists = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let playlist_port = playlists.local_addr().unwrap().port();
        let served = Arc::new(AtomicUsize::new(0));
        let count = served.clone();
        tokio::spawn(async move {
            let playlist = format!(
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n#EXT-X-MEDIA-SEQUENCE:0\n#EXTINF:10.0,\nhttpproxy://127.0.0.1:{inside_port}/x.ts\n#EXT-X-ENDLIST\n"
            );
            while let Ok((mut stream, _)) = playlists.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request).await;
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{playlist}",
                    playlist.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });

        let heard = stream_seconds(&tools, &format!("http://127.0.0.1:{playlist_port}/list.m3u8"), 1.0).await;
        assert_eq!(heard, Err("the source sent no sound".to_owned()));
        assert!(served.load(Ordering::SeqCst) >= 1, "ffmpeg did fetch the playlist, through the gate");
        assert_eq!(reached_inside.load(Ordering::SeqCst), 0, "and did not connect to what it names");
    }

    #[test]
    fn a_stream_that_points_at_a_local_file_plays_nothing() {
        let mut tools = real_tools();
        if !runs(&tools.ffmpeg, "-version") {
            return;
        }
        // No gate is needed to see this: the address never gets as far as a connection.
        tools.stream_gate = Some(shut_gate());
        let error = open_stream(&tools, "file:///etc/hostname").err().expect("no local file is ever played");
        assert_eq!(error.to_string(), "the source sent no sound");
    }

    /// A sound built into the program is heard from its first to its last second.
    #[test]
    fn a_built_in_reminder_is_decoded_in_full() {
        let tools = real_tools();
        if !runs(&tools.ffmpeg, "-version") {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        let reminder: &'static [u8] = include_bytes!("../assets/voice/maghrib.ogg");
        let heard = decode_seconds(open_clip(&tools, reminder).unwrap(), 120.0);
        assert!((16.0..=19.0).contains(&heard), "decoded {heard} s of a 17.4 s reminder");
    }

    /// A pipeline fed by hand, with no helper process behind it.
    fn fed_by_hand() -> (std::sync::mpsc::SyncSender<Vec<u8>>, Pipeline) {
        let (sender, blocks) = sync_channel(8);
        let blocks = Mutex::new(blocks);
        (sender, Pipeline { children: Vec::new(), blocks, current: Vec::new(), offset: 0, filler: 0 })
    }

    #[test]
    fn a_gap_in_the_source_is_silence_that_ends_on_a_whole_frame() {
        let (sender, mut pipeline) = fed_by_hand();
        let mut heard = Vec::new();
        let mut buffer = [0xAAu8; 5];

        // Nothing has arrived: the read does not hang, it hands out silence.
        assert_eq!(pipeline.read(&mut buffer).unwrap(), 5);
        heard.extend_from_slice(&buffer);

        // Sound arrives. Three more silent bytes complete the frame before it is passed on.
        sender.send(vec![1u8; 16]).unwrap();
        let mut buffer = [0xAAu8; 64];
        for _ in 0..2 {
            let count = pipeline.read(&mut buffer).unwrap();
            heard.extend_from_slice(&buffer[..count]);
        }
        assert_eq!(heard, [vec![0u8; 8], vec![1u8; 16]].concat());

        // The source ends: that is the end of the track, not more silence.
        std::mem::drop(sender);
        assert_eq!(pipeline.read(&mut buffer).unwrap(), 0);
    }

    #[test]
    fn sound_is_passed_on_unchanged_in_any_read_size() {
        let (sender, mut pipeline) = fed_by_hand();
        let sound: Vec<u8> = (0..=255u8).cycle().take(24).collect();
        sender.send(sound[..16].to_vec()).unwrap();
        sender.send(sound[16..].to_vec()).unwrap();
        std::mem::drop(sender);

        let mut heard = Vec::new();
        let mut buffer = [0u8; 7];
        loop {
            match pipeline.read(&mut buffer).unwrap() {
                0 => break,
                count => heard.extend_from_slice(&buffer[..count]),
            }
        }
        assert_eq!(heard, sound);
    }

    /// The whole road from ffmpeg's pipe to decoded samples, with songbird's own format probe:
    /// what the driver does when a track starts. Uses a tone ffmpeg makes itself, so no network.
    #[test]
    fn songbird_can_decode_what_ffmpeg_pipes_out() {
        use songbird::input::{
            codecs::{get_codec_registry, get_probe},
            core::{codecs::DecoderOptions, formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint},
        };

        let tools = Tools { ytdlp: "yt-dlp".to_owned(), ffmpeg: "ffmpeg".to_owned(), js_runtime: None, stream_gate: None };
        if !runs(&tools.ffmpeg, "-version") {
            eprintln!("ffmpeg is not installed: skipped");
            return;
        }
        let tone = ["-f", "lavfi", "-i", "sine=frequency=440:duration=1"];
        let pipeline = Pipeline::start(vec![ffmpeg_to_pcm(&tools, &tone, Stdio::null()).unwrap()]).unwrap();

        let stream = MediaSourceStream::new(pipeline.into_stream().input, Default::default());
        let probed = get_probe()
            .format(&Hint::new(), stream, &FormatOptions::default(), &MetadataOptions::default())
            .expect("songbird recognises the stream");
        let mut format = probed.format;
        let track = format.default_track().expect("one audio track").clone();
        assert_eq!(track.codec_params.sample_rate, Some(48_000));
        assert_eq!(track.codec_params.channels.map(|c| c.count()), Some(2));

        let mut decoder = get_codec_registry().make(&track.codec_params, &DecoderOptions::default()).unwrap();
        let mut frames = 0;
        while let Ok(packet) = format.next_packet() {
            frames += decoder.decode(&packet).unwrap().frames();
        }
        // One second of sound, all of it. This loop reads faster than ffmpeg writes, so the
        // pipeline may slip in a little silence while it waits, which is what it is for.
        assert!((48_000..60_000).contains(&frames), "decoded {frames} frames");
    }
}
