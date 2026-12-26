//! Settings read from the environment (and from `.env` when it exists).

use std::{env, path::PathBuf, time::Duration};

use anyhow::{Context as _, Result, bail};

#[derive(Debug, Clone)]
pub struct Config {
    pub discord_token: String,
    /// When set, slash commands are registered in this one server (they appear at once).
    /// When empty they are registered globally, which can take up to an hour to show.
    pub dev_guild_id: Option<u64>,
    pub database_path: PathBuf,
    pub news: Option<NewsConfig>,
    pub ytdlp_path: String,
    pub ffmpeg_path: String,
}

#[derive(Debug, Clone)]
pub struct NewsConfig {
    pub page_id: String,
    pub page_token: String,
    pub page_name: String,
    pub page_url: String,
    pub poll_every: Duration,
    /// Posts older than this are never sent, so a long outage does not end in a flood.
    pub max_age: Duration,
}

fn var(name: &str) -> Option<String> {
    env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn seconds(name: &str, default: u64, min: u64) -> Result<Duration> {
    let secs = match var(name) {
        Some(raw) => raw.parse::<u64>().with_context(|| format!("{name} must be a whole number of seconds"))?,
        None => default,
    };
    if secs < min {
        bail!("{name} must be at least {min} seconds");
    }
    Ok(Duration::from_secs(secs))
}

impl Config {
    pub fn from_env() -> Result<Self> {
        // A missing .env is fine: the service manager may set the variables itself.
        let _ = dotenvy::dotenv();

        let discord_token = var("DISCORD_TOKEN")
            .context("DISCORD_TOKEN is not set. Copy .env.example to .env and paste the bot token in it.")?;

        let dev_guild_id = match var("DEV_GUILD_ID") {
            Some(raw) => Some(raw.parse::<u64>().context("DEV_GUILD_ID must be a server ID (a number)")?),
            None => None,
        };

        let news = match (var("FB_PAGE_ID"), var("FB_PAGE_TOKEN")) {
            (Some(page_id), Some(page_token)) => Some(NewsConfig {
                page_id,
                page_token,
                page_name: var("NEWS_PAGE_NAME").unwrap_or_else(|| "Zwifty Instants".to_owned()),
                page_url: var("NEWS_PAGE_URL").unwrap_or_else(|| "https://www.facebook.com/zwiftyinstants".to_owned()),
                poll_every: seconds("NEWS_POLL_SECONDS", 120, 30)?,
                max_age: seconds("NEWS_MAX_AGE_SECONDS", 6 * 3600, 60)?,
            }),
            _ => None,
        };

        Ok(Self {
            discord_token,
            dev_guild_id,
            database_path: var("DATABASE_PATH").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("data/zwifty-bot.db")),
            news,
            ytdlp_path: var("YTDLP_PATH").unwrap_or_else(|| "yt-dlp".to_owned()),
            ffmpeg_path: var("FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".to_owned()),
        })
    }
}
