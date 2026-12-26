//! Zwifty news in a channel of the server.

use anyhow::{Context as _, bail};
use chrono::Utc;
use poise::serenity_prelude as serenity;

use super::{PREFIX, guild_id, whisper};
use crate::{
    Context, Error,
    config::NewsConfig,
    news::{self, Card},
};

fn news_config(ctx: Context<'_>) -> Result<&NewsConfig, Error> {
    ctx.data().config.news.as_ref().context("News is not set up on this bot yet: its owner has to add the Facebook page settings.")
}

/// Zwifty news, posted here as it goes out on Facebook.
#[poise::command(
    slash_command,
    prefix_command,
    guild_only,
    subcommands("channel", "off", "latest", "status"),
    subcommand_required,
    default_member_permissions = "MANAGE_GUILD"
)]
pub async fn news(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Choose the channel that gets every new Zwifty story.
#[poise::command(slash_command, prefix_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn channel(
    ctx: Context<'_>,
    #[description = "The channel for news (this one when left empty)"]
    #[channel_types("Text", "News")]
    channel: Option<serenity::GuildChannel>,
) -> Result<(), Error> {
    let config = news_config(ctx)?;
    let guild = guild_id(ctx)?;
    let target = channel.map_or(ctx.channel_id(), |c| c.id);

    // Proves the bot may write there before anything is saved.
    let hello = format!("News from **{}** will appear in this channel.", config.page_name);
    if let Err(error) = target.say(ctx.http(), hello).await {
        tracing::info!(%guild, channel = %target, %error, "cannot write to the chosen news channel");
        bail!("I cannot write in <#{target}>. Give me View Channel, Send Messages, Embed Links and Attach Files there.");
    }

    // Only stories published from now on are sent, so the channel does not start with a flood.
    ctx.data().db.set_news_channel(guild.get(), Some(target.get()), Utc::now().timestamp())?;
    whisper(ctx, format!("Done. New stories go to <#{target}>. `{PREFIX} news off` stops them.")).await
}

/// Stop posting news in this server.
#[poise::command(slash_command, prefix_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn off(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    ctx.data().db.set_news_channel(guild.get(), None, 0)?;
    whisper(ctx, format!("News is off for this server. `{PREFIX} news channel` turns it on again.")).await
}

/// Show the newest Zwifty story now.
#[poise::command(slash_command, prefix_command, guild_only, broadcast_typing)]
pub async fn latest(ctx: Context<'_>) -> Result<(), Error> {
    let config = news_config(ctx)?;
    ctx.defer().await?;
    let data = ctx.data();
    let posts = news::fetch(&data.http, config).await?;
    let Some(post) = posts.first() else { bail!("The page has no posts yet.") };

    let card = Card::build(&data.http, config, post).await;
    let mut reply = poise::CreateReply::default().embed(card.embed).components(card.buttons);
    if let Some(picture) = card.picture {
        reply = reply.attachment(picture);
    }
    ctx.send(reply).await?;
    Ok(())
}

/// Show where news goes in this server.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn status(ctx: Context<'_>) -> Result<(), Error> {
    let config = news_config(ctx)?;
    let guild = guild_id(ctx)?;
    let text = match ctx.data().db.news_target(guild.get())? {
        Some(target) => format!(
            "News from **{}** goes to <#{}>. The page is checked every {} seconds.",
            config.page_name,
            target.channel_id,
            config.poll_every.as_secs()
        ),
        None => format!("News is off for this server. `{PREFIX} news channel` turns it on."),
    };
    whisper(ctx, text).await
}
