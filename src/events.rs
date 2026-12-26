//! Things that happen without a command: messages that earn XP, new members, and presses on
//! menus and buttons.

use chrono::Utc;
use poise::serenity_prelude as serenity;

use crate::{Data, Error, commands, levels, quiz, welcome, xp};

pub async fn handle(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    data: &Data,
) -> Result<(), Error> {
    match event {
        serenity::FullEvent::Message { new_message } => on_message(ctx, new_message, data).await,
        serenity::FullEvent::GuildCreate { guild, is_new: Some(true) } => {
            tracing::info!(server = %guild.name, "added to a server");
            // Slash commands for the test server could not be registered before the bot was in
            // it. Now they can, without a restart.
            if data.config.dev_guild_id == Some(guild.id.get()) {
                let commands = commands::all();
                poise::builtins::register_in_guild(ctx, &commands, guild.id).await?;
                tracing::info!(count = commands.len(), "slash commands registered in the test server");
            }
            Ok(())
        }
        serenity::FullEvent::GuildMemberAddition { new_member } => welcome::greet(ctx, data, new_member).await,
        serenity::FullEvent::InteractionCreate { interaction: serenity::Interaction::Component(component) }
            if component.data.custom_id == commands::radio::PICK_MENU =>
        {
            commands::radio::on_pick(ctx, data, component).await
        }
        serenity::FullEvent::InteractionCreate { interaction: serenity::Interaction::Component(component) }
            if component.data.custom_id.starts_with(quiz::BUTTON_PREFIX) =>
        {
            commands::quiz::on_answer(ctx, data, component).await
        }
        _ => Ok(()),
    }
}

/// A member's message in a server counts towards where people are talking, earns XP (at most
/// once a minute), and may reach a new level.
async fn on_message(ctx: &serenity::Context, message: &serenity::Message, data: &Data) -> Result<(), Error> {
    let Some(guild) = message.guild_id else { return Ok(()) };
    // Only what people write counts: no bots, no webhooks, no "X joined the server" notices.
    let written_by_a_person = !message.author.bot
        && message.webhook_id.is_none()
        && matches!(message.kind, serenity::MessageType::Regular | serenity::MessageType::InlineReply);
    // A command typed for the bot is not chat.
    if !written_by_a_person || commands::starts_with_prefix(&message.content) {
        return Ok(());
    }

    let now = Utc::now().timestamp();
    // Prayer reminders go to the channel where people talked most lately.
    data.db.note_message(guild.get(), message.channel_id.get(), now)?;

    let amount = rand::random_range(xp::XP_PER_MESSAGE);
    let Some(change) = data.db.award_xp(guild.get(), message.author.id.get(), amount, now, xp::COOLDOWN_SECONDS)?
    else {
        return Ok(());
    };
    let roles = message.member.as_ref().map(|member| member.roles.as_slice()).unwrap_or_default();
    levels::after_xp(ctx, data, guild, message.author.id, roles, change, message.channel_id).await;
    Ok(())
}
