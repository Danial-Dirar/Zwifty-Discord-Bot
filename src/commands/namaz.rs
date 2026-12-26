//! Prayer times, and the switches for the reminders.

use chrono::Utc;
use poise::serenity_prelude as serenity;

use super::{PREFIX, Switch, card, guild_id, send_card, whisper};
use crate::{
    Context, Error,
    prayer::{self, City},
};

/// Today's prayer times. At each of them Zwifty reminds the server, in text and in voice.
#[poise::command(
    slash_command,
    prefix_command,
    guild_only,
    aliases("salah", "prayer"),
    subcommands("times", "reminders", "voice", "city")
)]
pub async fn namaz(ctx: Context<'_>) -> Result<(), Error> {
    show_times(ctx).await
}

/// Show today's prayer times.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn times(ctx: Context<'_>) -> Result<(), Error> {
    show_times(ctx).await
}

async fn show_times(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let settings = ctx.data().db.namaz_settings(guild.get())?;
    let city = City::from_key(&settings.city);
    let now = Utc::now();
    let today = prayer::day(now.with_timezone(&prayer::local_zone()).date_naive(), city);
    let (next, next_at, next_friday) = prayer::next(now, city);

    let mut lines: Vec<String> = today
        .times
        .iter()
        .map(|(prayer, at)| {
            let marker = if *at == next_at { "▸" } else { " " };
            format!("`{marker} {:<8}{:>8}`", prayer.name(today.is_friday()), prayer::clock(*at))
        })
        .collect();
    lines.push(String::new());
    lines.push(format!(
        "Next: **{}** at {} (<t:{}:R>)",
        next.name(next_friday),
        prayer::clock(next_at),
        next_at.timestamp()
    ));

    let on_off = |on: bool| if on { "on" } else { "off" };
    let embed = card()
        .title(format!("Prayer times · {}", city.label()))
        .description(lines.join("\n"))
        .footer(serenity::CreateEmbedFooter::new(format!(
            "Written reminder: {} · spoken in voice: {} · Karachi method, Hanafi Asr. A mosque's timetable can differ by a minute or two.",
            on_off(settings.reminders),
            on_off(settings.voice)
        )));
    send_card(ctx, embed).await
}

/// Turn the written reminder at each prayer time on or off, or show which it is.
#[poise::command(slash_command, prefix_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn reminders(
    ctx: Context<'_>,
    #[description = "On writes a reminder at each prayer time; off stops it"] switch: Option<Switch>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    if let Some(switch) = switch {
        db.set_namaz_reminders(guild.get(), switch == Switch::On)?;
    }
    let settings = db.namaz_settings(guild.get())?;
    let text = match (settings.reminders, settings.voice) {
        (true, _) => format!(
            "Written prayer reminders are on: at each prayer time I write one in the channel where people are talking. `{PREFIX} namaz reminders off` stops them."
        ),
        (false, true) => format!(
            "Written prayer reminders are off. I still say the reminder in voice: `{PREFIX} namaz voice off` stops that too."
        ),
        (false, false) => format!("Written prayer reminders are off. `{PREFIX} namaz reminders on` turns them on."),
    };
    whisper(ctx, text).await
}

/// Turn the spoken reminder in voice on or off, or show which it is.
#[poise::command(slash_command, prefix_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn voice(
    ctx: Context<'_>,
    #[description = "On says the reminder in voice at each prayer time; off stops it"] switch: Option<Switch>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    if let Some(switch) = switch {
        db.set_namaz_voice(guild.get(), switch == Switch::On)?;
    }
    let text = if db.namaz_settings(guild.get())?.voice {
        format!(
            "Spoken prayer reminders are on: at each prayer time I come to the voice channel with the most people, say the reminder and leave again. `{PREFIX} namaz voice off` stops that."
        )
    } else {
        format!("Spoken prayer reminders are off. `{PREFIX} namaz voice on` turns them on.")
    };
    whisper(ctx, text).await
}

/// Choose the city the prayer times are worked out for, or show which it is.
#[poise::command(slash_command, prefix_command, guild_only, required_permissions = "MANAGE_GUILD")]
pub async fn city(
    ctx: Context<'_>,
    #[description = "The divisional city nearest to the server's members"] city: Option<City>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    let text = match city {
        Some(city) => {
            db.set_namaz_city(guild.get(), city.key())?;
            format!("Prayer times now follow **{}**.", city.label())
        }
        None => format!(
            "Prayer times follow **{}**. To change it: `{PREFIX} namaz city` and one of Dhaka, Chattogram, Rajshahi, Khulna, Barishal, Sylhet, Rangpur, Mymensingh.",
            City::from_key(&db.namaz_settings(guild.get())?.city).label()
        ),
    };
    whisper(ctx, text).await
}
