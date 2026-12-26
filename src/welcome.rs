//! A card for every new member, in the channel the server chose.

use anyhow::{Context as _, Result};
use poise::serenity_prelude::{self as serenity, Mentionable as _};

use crate::{
    Data,
    cards::{self, WelcomeCard},
    text, xp,
};

/// Draws the welcome card for someone, ready to attach to a message.
pub async fn card(
    http: &reqwest::Client,
    user: &serenity::User,
    name: &str,
    server: &str,
    member_number: u64,
) -> Result<serenity::CreateAttachment> {
    let avatar = cards::download_avatar(http, user).await;
    let (name, server) = (name.to_owned(), server.to_owned());
    let png = tokio::task::spawn_blocking(move || {
        WelcomeCard { name: &name, avatar: avatar.as_deref(), server: &server, member_number }.png()
    })
    .await
    .context("drawing the welcome card was interrupted")??;
    Ok(serenity::CreateAttachment::bytes(png, cards::WELCOME_FILE))
}

/// Someone joined a server. A member who comes back gets the level roles they had earned, and
/// when the server chose a welcome channel, a card is posted there.
pub async fn greet(ctx: &serenity::Context, data: &Data, member: &serenity::Member) -> Result<()> {
    if member.user.bot {
        return Ok(());
    }
    let guild = member.guild_id;
    if let Some(stats) = data.db.member_xp(guild.get(), member.user.id.get())? {
        data.roles.give_earned(&ctx.http, &data.db, guild, member.user.id, xp::level(stats.xp), &member.roles).await;
    }

    let Some(channel) = data.db.welcome_channel(guild.get())? else { return Ok(()) };
    let (server, members) = ctx
        .cache
        .guild(guild)
        .map(|guild| (guild.name.clone(), guild.member_count))
        .context("the server is not in the cache yet")?;
    let picture = card(&data.http, &member.user, member.display_name(), &server, members).await?;
    let message = serenity::CreateMessage::new()
        .content(format!("Welcome {} to **{}**!", member.mention(), text::clean(&server, 100)))
        .add_file(picture)
        // The new member is pinged, and nobody else.
        .allowed_mentions(serenity::CreateAllowedMentions::new().users([member.user.id]));
    serenity::ChannelId::new(channel)
        .send_message(&ctx.http, message)
        .await
        .context("Discord refused the welcome message")?;
    Ok(())
}
