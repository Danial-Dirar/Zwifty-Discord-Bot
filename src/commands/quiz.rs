//! The news quiz in chat.

use std::time::Duration;

use anyhow::{Context as _, bail};
use chrono::Utc;
use poise::serenity_prelude::{self as serenity, Mentionable as _};

use super::{PREFIX, card, guild_id, send_card, whisper};
use crate::{
    Context, Data, Error, levels,
    quiz::{self, Answered, Pick, Question},
    text::clean,
};

const ANSWER_TIME: Duration = Duration::from_secs(20);
/// What a right answer earns.
const XP_FOR_RIGHT: u64 = 20;
/// Discord's limit for the text on a button.
const BUTTON_TEXT: usize = 80;

/// A question from today's Zwifty news. Everyone has 20 seconds; a right answer earns XP.
#[poise::command(slash_command, prefix_command, guild_only, broadcast_typing)]
pub async fn quiz(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    let config = data
        .config
        .news
        .as_ref()
        .context("The quiz needs Zwifty news, which is not set up on this bot yet: its owner has to add the Facebook page settings.")?;
    // Held until this command ends, however it ends.
    let Some(_turn) = data.quiz.take_turn(ctx.channel_id()) else {
        return whisper(ctx, "A question is still open in this channel. Answer that one first.").await;
    };
    ctx.defer().await?;

    let posts = data.quiz.posts(&data.http, config).await?;
    let question = quiz::make(&posts, &|key| data.quiz.was_asked(guild, key), &mut rand::rng());
    let Some(question) = question else {
        bail!("You have had every question today's stories hold. New ones come with the next stories.");
    };
    data.quiz.remember(guild, &question.key);

    let closes = Utc::now().timestamp() + ANSWER_TIME.as_secs() as i64;
    let asked = poise::CreateReply::default()
        .embed(
            card()
                .title("News quiz")
                .description(format!(
                    "{}`_____`{}\n\nCloses <t:{closes}:R>.",
                    clean(&question.before, 400),
                    clean(&question.after, 400)
                ))
                .footer(serenity::CreateEmbedFooter::new(format!(
                    "One answer each · a right answer earns {XP_FOR_RIGHT} XP"
                ))),
        )
        .components(vec![choices(&question, false)]);
    let reply = ctx.send(asked).await?;
    let message = reply.message().await?.id;

    data.quiz.open(message);
    tokio::time::sleep(ANSWER_TIME).await;
    let picks = data.quiz.close(message);

    let winners: Vec<&Pick> = picks.iter().filter(|pick| pick.choice == question.answer).collect();
    let outcome = if picks.is_empty() {
        "Nobody answered.".to_owned()
    } else if winners.is_empty() {
        format!("Nobody got it right. {} tried.", people(picks.len()))
    } else {
        let names: Vec<String> = winners.iter().map(|pick| pick.user.mention().to_string()).collect();
        format!("✅ {} · +{XP_FOR_RIGHT} XP\n{} of {} right.", names.join(", "), winners.len(), people(picks.len()))
    };
    let mut rows = vec![choices(&question, true)];
    if let Some(link) = &question.link {
        rows.push(serenity::CreateActionRow::Buttons(vec![serenity::CreateButton::new_link(link).label("Read the story")]));
    }
    let answered = poise::CreateReply::default()
        .embed(card().title("News quiz").description(format!(
            "{}**{}**{}\n\n{outcome}",
            clean(&question.before, 400),
            clean(&question.choices[question.answer], 100),
            clean(&question.after, 400)
        )))
        .components(rows);
    reply.edit(ctx, answered).await?;

    for pick in &picks {
        let right = pick.choice == question.answer;
        data.db.record_quiz_answer(guild.get(), pick.user.get(), right)?;
        if right {
            let change = data.db.add_xp(guild.get(), pick.user.get(), XP_FOR_RIGHT)?;
            levels::after_xp(ctx.serenity_context(), data, guild, pick.user, &pick.roles, change, ctx.channel_id()).await;
        }
    }
    Ok(())
}

fn people(count: usize) -> String {
    if count == 1 { "1 person".to_owned() } else { format!("{count} people") }
}

/// The four choices as buttons. Once the question is closed they no longer react, and the right
/// one is green.
fn choices(question: &Question, closed: bool) -> serenity::CreateActionRow {
    let buttons = question
        .choices
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            let style = match (closed, index == question.answer) {
                (false, _) => serenity::ButtonStyle::Primary,
                (true, true) => serenity::ButtonStyle::Success,
                (true, false) => serenity::ButtonStyle::Secondary,
            };
            serenity::CreateButton::new(format!("{}{index}", quiz::BUTTON_PREFIX))
                .label(crate::text::truncate(choice, BUTTON_TEXT))
                .style(style)
                .disabled(closed)
        })
        .collect();
    serenity::CreateActionRow::Buttons(buttons)
}

/// A member pressed one of the choices.
pub async fn on_answer(
    ctx: &serenity::Context,
    data: &Data,
    press: &serenity::ComponentInteraction,
) -> Result<(), Error> {
    let choice = press.data.custom_id.strip_prefix(quiz::BUTTON_PREFIX).and_then(|number| number.parse::<usize>().ok());
    let text = match choice.filter(|choice| *choice < quiz::CHOICES) {
        None => "That button is not an answer.".to_owned(),
        Some(choice) => {
            let roles = press.member.as_ref().map(|member| member.roles.clone()).unwrap_or_default();
            match data.quiz.answer(press.message.id, Pick { user: press.user.id, roles, choice }) {
                Answered::Recorded => "Your answer is in. The right one shows when time is up.".to_owned(),
                Answered::Already => "You have answered this one already. One answer each.".to_owned(),
                Answered::Closed => format!("This question is closed. `{PREFIX} quiz` asks a new one."),
            }
        }
    };
    let answer = serenity::CreateInteractionResponseMessage::new().content(text).ephemeral(true);
    press.create_response(&ctx.http, serenity::CreateInteractionResponse::Message(answer)).await?;
    Ok(())
}

/// Show who has answered the most quiz questions right.
#[poise::command(slash_command, prefix_command, guild_only, aliases("qtop"))]
pub async fn quiztop(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let top = ctx.data().db.quiz_top(guild.get(), 10)?;
    if top.is_empty() {
        return whisper(ctx, format!("Nobody has a right answer yet. `{PREFIX} quiz` asks a question.")).await;
    }
    let lines: Vec<String> = top
        .iter()
        .enumerate()
        .map(|(index, score)| {
            format!("`{:>2}` <@{}> · {} right of {}", index + 1, score.user_id, score.correct, score.played)
        })
        .collect();
    send_card(ctx, card().title("News quiz · most right answers").description(lines.join("\n"))).await
}
