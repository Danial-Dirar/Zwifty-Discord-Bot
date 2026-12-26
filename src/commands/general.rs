//! Help and health.

use std::time::Instant;

use poise::serenity_prelude as serenity;

use super::{PREFIX, card, send_card};
use crate::{Context, Error};

/// The list of commands. Also shown when a member types the prefix and nothing else.
pub fn help_card() -> serenity::CreateEmbed {
    card()
        .title("Zwifty")
        .description(format!(
            "Music, world radio, Zwifty news and its quiz, levels, welcome cards, prayer reminders and memes.\n\
             Type `{PREFIX}` and a command, for example `{PREFIX} play never gonna give you up`. \
             Every command also works with `/`."
        ))
        .field(
            "Music",
            "`play` a YouTube link, playlist or song name\n\
             `pause` · `resume` · `skip` · `stop`\n\
             `queue` · `nowplaying` · `remove 3` · `shuffle` · `loop`\n\
             `volume 80` · `leave`",
            false,
        )
        .field(
            "Radio",
            "`radio play` a station name, for example `radio play BBC World Service`\n\
             `radio top` the most listened stations; add a country code or a genre: `radio top BD`, `radio top jazz`\n\
             `radio stop`",
            false,
        )
        .field(
            "News",
            "`news latest` the newest Zwifty story\n\
             `news channel` choose where new stories go · `news off` (server managers)\n\
             `news status`\n\
             `quiz` a question from today's stories, 20 seconds to answer · `quiztop`",
            false,
        )
        .field(
            "Levels",
            "Chatting earns XP, and so does a right quiz answer.\n\
             `rank` your card · `leaderboard` the top ten\n\
             `levelrole add 5 @role` gives a role at a level · `levelrole remove 5` · `levelrole list`\n\
             `levelups on` or `levelups off` for the announcements (server managers)",
            false,
        )
        .field(
            "Welcome",
            "`welcome channel` choose where new members get a card · `welcome off` (server managers)\n\
             `welcome test` see the card",
            false,
        )
        .field(
            "Prayer times",
            "`namaz` today's times. At each one Zwifty writes a reminder where people are talking and says it in voice.\n\
             `namaz city Sylhet` · `namaz reminders off` · `namaz voice off` (server managers)",
            false,
        )
        .field("Fun", "`meme` a random meme; name a subreddit to choose where from: `meme ProgrammerHumor`", false)
        .footer(serenity::CreateEmbedFooter::new(format!(
            "Short forms: {PREFIX} p (play), q (queue), np (nowplaying), vol (volume), lb (leaderboard)"
        )))
}

/// Show what Zwifty can do.
#[poise::command(slash_command, prefix_command)]
pub async fn help(ctx: Context<'_>) -> Result<(), Error> {
    send_card(ctx, help_card()).await
}

/// Check that Zwifty answers, and how fast.
#[poise::command(slash_command, prefix_command)]
pub async fn ping(ctx: Context<'_>) -> Result<(), Error> {
    let started = Instant::now();
    let reply = ctx.say("Pong.").await?;
    let took = started.elapsed().as_millis();
    reply.edit(ctx, poise::CreateReply::default().content(format!("Pong. Discord answered in {took} ms."))).await?;
    Ok(())
}
