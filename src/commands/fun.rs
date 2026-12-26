//! Fun: random memes.

use std::time::Duration;

use anyhow::{Context as _, bail};
use poise::serenity_prelude as serenity;
use serde::Deserialize;

use super::{card, send_card};
use crate::{Context, Error, text::clean};

/// A free service that hands out random Reddit memes: https://github.com/D3vd/Meme_Api
const MEME_API: &str = "https://meme-api.com/gimme";
const TRIES: usize = 4;

#[derive(Debug, Deserialize)]
struct Meme {
    #[serde(rename = "postLink", default)]
    post_link: String,
    #[serde(default)]
    subreddit: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    nsfw: bool,
    #[serde(default)]
    spoiler: bool,
    #[serde(default)]
    ups: i64,
}

impl Meme {
    /// Safe to show anywhere: not adult, not hidden, and a picture Discord can display.
    fn is_showable(&self) -> bool {
        !self.nsfw && !self.spoiler && self.url.starts_with("https://")
    }
}

/// Subreddit names are 2 to 21 letters, digits or underscores.
fn valid_subreddit(name: &str) -> bool {
    (2..=21).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Post a random meme.
#[poise::command(slash_command, prefix_command, user_cooldown = 3, broadcast_typing)]
pub async fn meme(
    ctx: Context<'_>,
    #[description = "A subreddit to take it from, for example ProgrammerHumor"]
    #[max_length = 24]
    subreddit: Option<String>,
) -> Result<(), Error> {
    let subreddit = subreddit.map(|s| s.trim().trim_start_matches("r/").to_owned()).filter(|s| !s.is_empty());
    if let Some(name) = &subreddit
        && !valid_subreddit(name) {
            bail!("That is not a subreddit name. Use letters, digits and underscores, for example `ProgrammerHumor`.");
        }
    ctx.defer().await?;
    let address = match &subreddit {
        Some(name) => format!("{MEME_API}/{name}"),
        None => MEME_API.to_owned(),
    };

    let http = &ctx.data().http;
    let mut found = None;
    for _ in 0..TRIES {
        let response = http.get(&address).timeout(Duration::from_secs(10)).send().await;
        let response = response.map_err(|e| e.without_url()).context("The meme service did not answer.")?;
        if !response.status().is_success() {
            match &subreddit {
                Some(name) => bail!("No memes came back from r/{name}. Check the name."),
                None => bail!("The meme service is having a bad day. Try again in a bit."),
            }
        }
        let meme: Meme = response.json().await.map_err(|e| e.without_url()).context("The meme service sent nonsense.")?;
        if meme.is_showable() {
            found = Some(meme);
            break;
        }
    }
    let Some(meme) = found else {
        bail!("Only adult or hidden posts came up there, and those are not shown. Try another subreddit.");
    };

    let mut embed = card()
        .title(clean(&meme.title, 200))
        .image(&meme.url)
        .footer(serenity::CreateEmbedFooter::new(format!("r/{} · {} upvotes", meme.subreddit, meme.ups)));
    if meme.post_link.starts_with("https://") {
        embed = embed.url(&meme.post_link);
    }
    send_card(ctx, embed).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_service_answer() {
        let meme: Meme = serde_json::from_str(
            r#"{"postLink":"https://redd.it/abc","subreddit":"me_irl","title":"me_irl",
                "url":"https://i.redd.it/x.gif","nsfw":false,"spoiler":false,"author":"someone","ups":967,
                "preview":["https://preview.redd.it/x.png"]}"#,
        )
        .unwrap();
        assert!(meme.is_showable());
        assert_eq!((meme.subreddit.as_str(), meme.ups), ("me_irl", 967));
    }

    #[test]
    fn adult_hidden_and_plain_http_posts_are_not_shown() {
        let base = r#"{"title":"t","url":"https://i.redd.it/x.png""#;
        let nsfw: Meme = serde_json::from_str(&format!("{base},\"nsfw\":true}}")).unwrap();
        let spoiler: Meme = serde_json::from_str(&format!("{base},\"spoiler\":true}}")).unwrap();
        let plain: Meme = serde_json::from_str(r#"{"title":"t","url":"http://i.redd.it/x.png"}"#).unwrap();
        assert!(!nsfw.is_showable());
        assert!(!spoiler.is_showable());
        assert!(!plain.is_showable());
    }

    #[test]
    fn subreddit_names_are_checked() {
        assert!(valid_subreddit("ProgrammerHumor"));
        assert!(valid_subreddit("me_irl"));
        assert!(!valid_subreddit("a"));
        assert!(!valid_subreddit("../gimme"));
        assert!(!valid_subreddit("name with spaces"));
        assert!(!valid_subreddit(&"x".repeat(22)));
    }
}
