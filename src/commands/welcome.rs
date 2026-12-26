//! Welcome cards: where they go, and a way to see one.

use anyhow::{Context as _, bail};
use poise::serenity_prelude as serenity;

use super::{PREFIX, guild_id, whisper};
use crate::{Context, Error, welcome as cards};

/// A card that welcomes each new member.
#[poise::command(
    slash_command,
    prefix_command,
    guild_only,
    subcommands("channel", "off", "test"),
    subcommand_required,
    default_member_permissions = "MANAGE_GUILD"
)]
pub async fn welcome(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Choose the channel where new members are welcomed with a card.
#[poise::command(slash_command, prefix_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn channel(
    ctx: Context<'_>,
    #[description = "The channel for welcome cards (this one when left empty)"]
    #[channel_types("Text", "News")]
    channel: Option<serenity::GuildChannel>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let target = channel.map_or(ctx.channel_id(), |c| c.id);

    // Proves the bot may write there before anything is saved.
    if let Err(error) = target.say(ctx.http(), "New members will be welcomed in this channel.").await {
        tracing::info!(%guild, channel = %target, %error, "cannot write to the chosen welcome channel");
        bail!("I cannot write in <#{target}>. Give me View Channel, Send Messages and Attach Files there.");
    }
    ctx.data().db.set_welcome_channel(guild.get(), Some(target.get()))?;
    whisper(
        ctx,
        format!(
            "Done. New members get a card in <#{target}>. `{PREFIX} welcome test` shows what it looks like; `{PREFIX} welcome off` stops it."
        ),
    )
    .await
}

/// Stop welcoming new members.
#[poise::command(slash_command, prefix_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn off(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    ctx.data().db.set_welcome_channel(guild.get(), None)?;
    whisper(ctx, format!("Welcome cards are off. `{PREFIX} welcome channel` turns them on again.")).await
}

/// Show the welcome card, with you on it.
#[poise::command(slash_command, prefix_command, guild_only, broadcast_typing)]
pub async fn test(ctx: Context<'_>) -> Result<(), Error> {
    guild_id(ctx)?;
    ctx.defer().await?;
    let (server, members) =
        ctx.guild().map(|guild| (guild.name.clone(), guild.member_count)).context("I do not know this server yet. Try again in a moment.")?;
    let name = match ctx.author_member().await {
        Some(member) => member.display_name().to_owned(),
        None => ctx.author().display_name().to_owned(),
    };
    let picture = cards::card(&ctx.data().http, ctx.author(), &name, &server, members).await?;
    ctx.send(poise::CreateReply::default().attachment(picture)).await?;
    Ok(())
}
