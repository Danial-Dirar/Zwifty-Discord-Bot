//! Zwifty news: reads the newest posts of the Facebook page and sends each new one, once, to the
//! news channel of every server that asked for it.

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, Utc};
use poise::serenity_prelude as serenity;
use serde::Deserialize;

use crate::{config::NewsConfig, db::Db, text};

const GRAPH: &str = "https://graph.facebook.com/v27.0";
/// Posts read on each check. Zwifty posts at most ten an hour, so this covers a long gap.
const FETCH_LIMIT: u32 = 25;
/// Zwifty yellow.
pub const BRAND_COLOUR: u32 = 0xFFD60A;
/// Discord allows 4096 characters in an embed description.
const CAPTION_LIMIT: usize = 3_500;
/// A poster is well under this; a larger file is linked, not uploaded.
const IMAGE_LIMIT: usize = 8 * 1024 * 1024;
const PICTURE_NAME: &str = "zwifty.jpg";

#[derive(Debug, Clone, Deserialize)]
pub struct Post {
    pub id: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub full_picture: Option<String>,
    #[serde(default)]
    pub permalink_url: Option<String>,
    /// As Facebook writes it: `2026-12-25T17:30:25+0000`.
    pub created_time: String,
    #[serde(default)]
    pub status_type: Option<String>,
}

impl Post {
    pub fn created(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_str(&self.created_time, "%Y-%m-%dT%H:%M:%S%z").ok().map(|t| t.with_timezone(&Utc))
    }

    fn is_video(&self) -> bool {
        self.status_type.as_deref() == Some("added_video")
            || self.permalink_url.as_deref().is_some_and(|u| u.contains("/reel/") || u.contains("/videos/"))
    }
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    data: Vec<Post>,
}

#[derive(Deserialize)]
struct GraphFailure {
    error: GraphError,
}

#[derive(Deserialize)]
struct GraphError {
    #[serde(default)]
    message: String,
    #[serde(default)]
    code: i64,
}

/// The newest posts of the page, newest first.
pub async fn fetch(http: &reqwest::Client, config: &NewsConfig) -> Result<Vec<Post>> {
    let response = http
        .get(format!("{GRAPH}/{}/posts", config.page_id))
        .query(&[
            ("fields", "id,message,full_picture,permalink_url,created_time,status_type"),
            ("limit", &FETCH_LIMIT.to_string()),
        ])
        // The token travels in a header, so it can never end up in a logged address.
        .bearer_auth(&config.page_token)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Facebook could not be reached")?;

    let status = response.status();
    let body = response.bytes().await.map_err(|e| e.without_url()).context("Facebook's answer was cut short")?;
    if !status.is_success() {
        match serde_json::from_slice::<GraphFailure>(&body) {
            Ok(failure) if failure.error.code == 190 => {
                bail!("Facebook refused the page token (it expired or was withdrawn). Put a new FB_PAGE_TOKEN in .env.")
            }
            Ok(failure) => bail!("Facebook error {}: {}", failure.error.code, failure.error.message),
            Err(_) => bail!("Facebook answered with HTTP {status}"),
        }
    }
    Ok(serde_json::from_slice::<Page>(&body).context("Facebook's answer was not understood")?.data)
}

/// The posts one server should get now, oldest first: made after the server turned news on, not
/// older than `max_age`, and not sent there before.
pub fn due(
    posts: &[Post],
    since: i64,
    now: i64,
    max_age: Duration,
    already_sent: impl Fn(&str) -> bool,
) -> Vec<&Post> {
    let oldest_allowed = now - max_age.as_secs() as i64;
    let mut due: Vec<(i64, &Post)> = posts
        .iter()
        .filter_map(|post| Some((post.created()?.timestamp(), post)))
        .filter(|(created, post)| *created >= since && *created >= oldest_allowed && !already_sent(&post.id))
        .collect();
    due.sort_by_key(|(created, _)| *created);
    due.into_iter().map(|(_, post)| post).collect()
}

/// One post laid out for Discord: caption, poster and a button to the post.
pub struct Card {
    pub embed: serenity::CreateEmbed,
    pub picture: Option<serenity::CreateAttachment>,
    pub buttons: Vec<serenity::CreateActionRow>,
}

impl Card {
    pub async fn build(http: &reqwest::Client, config: &NewsConfig, post: &Post) -> Self {
        let mut embed = serenity::CreateEmbed::new()
            .author(serenity::CreateEmbedAuthor::new(&config.page_name).url(&config.page_url))
            .colour(BRAND_COLOUR);
        if let Some(caption) = post.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            embed = embed.description(text::truncate(caption, CAPTION_LIMIT));
        }
        if let Some(stamp) =
            post.created().and_then(|t| serenity::Timestamp::from_unix_timestamp(t.timestamp()).ok())
        {
            embed = embed.timestamp(stamp);
        }

        // Facebook picture addresses stop working after a while, so the picture is uploaded to
        // Discord. If that fails, the address is used as it is.
        let mut picture = None;
        if let Some(address) = post.full_picture.as_deref() {
            match download(http, address).await {
                Ok(bytes) => {
                    picture = Some(serenity::CreateAttachment::bytes(bytes, PICTURE_NAME));
                    embed = embed.attachment(PICTURE_NAME);
                }
                Err(error) => {
                    tracing::warn!(post = %post.id, %error, "could not copy the picture; linking it");
                    embed = embed.image(address);
                }
            }
        }

        let mut buttons = Vec::new();
        if let Some(link) = post.permalink_url.as_deref().filter(|u| u.starts_with("https://")) {
            let label = if post.is_video() { "Watch on Facebook" } else { "Open on Facebook" };
            let button = serenity::CreateButton::new_link(link).label(label);
            buttons.push(serenity::CreateActionRow::Buttons(vec![button]));
        }

        Self { embed, picture, buttons }
    }

    pub async fn send(self, discord: &serenity::Http, channel: serenity::ChannelId) -> Result<()> {
        let mut message = serenity::CreateMessage::new().embed(self.embed).components(self.buttons);
        if let Some(picture) = self.picture {
            message = message.add_file(picture);
        }
        channel.send_message(discord, message).await.context("Discord refused the news message")?;
        Ok(())
    }
}

async fn download(http: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let response = http
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.without_url())?;
    if response.content_length().is_some_and(|len| len as usize > IMAGE_LIMIT) {
        bail!("the picture is too large");
    }
    let bytes = response.bytes().await.map_err(|e| e.without_url())?;
    if bytes.len() > IMAGE_LIMIT {
        bail!("the picture is too large");
    }
    Ok(bytes.to_vec())
}

/// One round: read the page, then bring every subscribed server up to date.
pub async fn deliver_new(discord: &serenity::Http, http: &reqwest::Client, config: &NewsConfig, db: &Db) -> Result<()> {
    let targets = db.news_targets()?;
    if targets.is_empty() {
        return Ok(());
    }
    let posts = fetch(http, config).await?;
    let now = Utc::now().timestamp();

    for target in targets {
        let pending = due(&posts, target.since, now, config.max_age, |id| {
            db.news_delivered(id, target.guild_id).unwrap_or(true)
        });
        let channel = serenity::ChannelId::new(target.channel_id);
        for post in pending {
            match Card::build(http, config, post).await.send(discord, channel).await {
                Ok(()) => db.mark_news_delivered(&post.id, target.guild_id, now)?,
                Err(error) => {
                    // Keep the order: the rest waits for the next round.
                    tracing::warn!(guild = target.guild_id, post = %post.id, error = format!("{error:#}"), "news not sent");
                    break;
                }
            }
        }
    }

    // Anything this old can no longer be due, so its record is not needed.
    db.prune_news_delivered(now - 30 * 24 * 3600)?;
    Ok(())
}

/// Runs for the life of the bot.
pub async fn run(discord: Arc<serenity::Http>, http: reqwest::Client, config: NewsConfig, db: Db) {
    tracing::info!(every = ?config.poll_every, page = %config.page_name, "news watcher started");
    let mut ticker = tokio::time::interval(config.poll_every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if let Err(error) = deliver_new(&discord, &http, &config, &db).await {
            tracing::warn!(error = format!("{error:#}"), "news check failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live: reads the real page. Needs FB_PAGE_ID and FB_PAGE_TOKEN in the environment.
    #[tokio::test]
    #[ignore = "uses the network and the page token"]
    async fn live_page_posts_and_picture() {
        let config = NewsConfig {
            page_id: std::env::var("FB_PAGE_ID").expect("FB_PAGE_ID"),
            page_token: std::env::var("FB_PAGE_TOKEN").expect("FB_PAGE_TOKEN"),
            page_name: "Zwifty Instants".to_owned(),
            page_url: "https://www.facebook.com/zwiftyinstants".to_owned(),
            poll_every: Duration::from_secs(120),
            max_age: Duration::from_secs(6 * 3600),
        };
        let http = reqwest::Client::new();
        let posts = fetch(&http, &config).await.unwrap();
        assert!(!posts.is_empty());
        assert!(posts.iter().all(|p| p.created().is_some()), "every date was understood");
        let newest = &posts[0];
        println!("{} posts; newest {} at {}", posts.len(), newest.id, newest.created_time);

        let card = Card::build(&http, &config, newest).await;
        assert_eq!(card.picture.is_some(), newest.full_picture.is_some(), "the picture was copied");
        assert_eq!(card.buttons.len(), 1);

        // A wrong token is reported in plain words, and the token itself is never in the message.
        let wrong = NewsConfig { page_token: "not-a-real-token".to_owned(), ..config };
        let error = format!("{:#}", fetch(&http, &wrong).await.unwrap_err());
        println!("wrong token: {error}");
        assert!(error.contains("Facebook"));
        assert!(!error.contains("not-a-real-token"));
    }

    fn post(id: &str, created_time: &str) -> Post {
        Post {
            id: id.to_owned(),
            message: None,
            full_picture: None,
            permalink_url: None,
            created_time: created_time.to_owned(),
            status_type: None,
        }
    }

    fn unix(text: &str) -> i64 {
        post("x", text).created().unwrap().timestamp()
    }

    #[test]
    fn reads_what_facebook_sends() {
        let page: Page = serde_json::from_str(
            r#"{"data":[{"id":"1_2","message":"Headline","full_picture":"https://example.org/p.jpg",
                "permalink_url":"https://www.facebook.com/reel/123/","created_time":"2026-12-25T17:30:25+0000",
                "status_type":"added_video"},
               {"id":"1_3","created_time":"2026-12-25T16:00:00+0000"}],
               "paging":{"next":"https://example.org/next"}}"#,
        )
        .unwrap();
        assert_eq!(page.data.len(), 2);
        assert_eq!(page.data[0].created().unwrap().to_rfc3339(), "2026-12-25T17:30:25+00:00");
        assert!(page.data[0].is_video());
        assert!(!page.data[1].is_video());
        assert_eq!(page.data[1].message, None);
    }

    #[test]
    fn only_new_unsent_recent_posts_are_due_oldest_first() {
        let posts = [
            post("newest", "2026-12-25T12:00:00+0000"),
            post("sent", "2026-12-25T11:00:00+0000"),
            post("middle", "2026-12-25T10:00:00+0000"),
            post("before-subscribing", "2026-12-25T08:00:00+0000"),
            post("unreadable-date", "yesterday"),
        ];
        let since = unix("2026-12-25T09:00:00+0000");
        let now = unix("2026-12-25T12:05:00+0000");
        let due = due(&posts, since, now, Duration::from_secs(6 * 3600), |id| id == "sent");
        let ids: Vec<&str> = due.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["middle", "newest"]);
    }

    #[test]
    fn posts_missed_during_a_long_outage_are_not_flooded() {
        let posts = [post("fresh", "2026-12-25T11:30:00+0000"), post("stale", "2026-12-25T02:00:00+0000")];
        let now = unix("2026-12-25T12:00:00+0000");
        let due = due(&posts, 0, now, Duration::from_secs(6 * 3600), |_| false);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, "fresh");
    }
}
