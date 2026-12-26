//! Prayer reminders: written where the server is talking, and spoken where it is listening.
//!
//! When a prayer time comes, each server gets a short message in the text channel where people
//! talked most lately, and the bot says the reminder in the voice channel with the most people.
//! Both can be turned off for a server.

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use chrono::{DateTime, FixedOffset, Utc};
use poise::serenity_prelude as serenity;

use crate::{
    audio::Audio,
    db::{Db, NamazSettings},
    news::BRAND_COLOUR,
    prayer::{self, City, Prayer},
};

const CHECK_EVERY: Duration = Duration::from_secs(20);
/// A reminder is still sent this long after the prayer's time, for example after a restart.
/// Later than that it is skipped.
const GRACE_MINUTES: i64 = 10;
/// How many of the busiest channels are tried, for when the bot may not write in the first.
const BUSIEST_TRIED: usize = 4;
/// Checks between two clean-ups of old channel activity: about an hour.
const CHECKS_PER_CLEANUP: u64 = 180;

/// A prayer whose time has come, for one server.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reminder {
    prayer: Prayer,
    at: DateTime<FixedOffset>,
    friday: bool,
    city: City,
    settings: NamazSettings,
}

/// Runs for the life of the bot.
pub async fn run(ctx: serenity::Context, db: Db, audio: Arc<Audio>) {
    tracing::info!(every = ?CHECK_EVERY, "prayer reminders started");
    let mut ticker = tokio::time::interval(CHECK_EVERY);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut checks = 0u64;
    loop {
        ticker.tick().await;
        let now = Utc::now();
        for guild in ctx.cache.guilds() {
            match due(&db, guild, now) {
                Ok(Some(reminder)) => {
                    tokio::spawn(remind(ctx.clone(), db.clone(), audio.clone(), guild, reminder));
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%guild, error = format!("{error:#}"), "prayer time check failed"),
            }
        }
        checks += 1;
        if checks.is_multiple_of(CHECKS_PER_CLEANUP)
            && let Err(error) = db.prune_chat_activity(now.timestamp())
        {
            tracing::warn!(error = format!("{error:#}"), "could not clear old channel activity");
        }
    }
}

/// The reminder a server should get now, if any. It is marked as given at once, so it cannot go
/// out twice.
fn due(db: &Db, guild: serenity::GuildId, now: DateTime<Utc>) -> Result<Option<Reminder>> {
    let settings = db.namaz_settings(guild.get())?;
    if !settings.reminders && !settings.voice {
        return Ok(None);
    }
    let city = City::from_key(&settings.city);
    let grace = chrono::Duration::minutes(GRACE_MINUTES);
    let Some((prayer, at, friday)) = prayer::due(now, city, settings.last, grace) else { return Ok(None) };
    db.set_namaz_last(guild.get(), at.timestamp())?;
    Ok(Some(Reminder { prayer, at, friday, city, settings }))
}

async fn remind(ctx: serenity::Context, db: Db, audio: Arc<Audio>, guild: serenity::GuildId, reminder: Reminder) {
    let name = reminder.prayer.name(reminder.friday);
    if reminder.settings.reminders {
        match write(&ctx, &db, guild, &reminder).await {
            Ok(Some(channel)) => tracing::info!(%guild, %channel, prayer = name, "prayer reminder written"),
            Ok(None) => tracing::info!(%guild, prayer = name, "no channel to write the prayer reminder in"),
            Err(error) => tracing::warn!(%guild, error = format!("{error:#}"), "prayer reminder not written"),
        }
    }
    if reminder.settings.voice {
        let volume = || db.volume(guild.get()).map_or(1.0, |percent| f32::from(percent) / 100.0);
        match audio.announce(&ctx, guild, sound(reminder.prayer, reminder.friday), &volume).await {
            Ok(true) => tracing::info!(%guild, prayer = name, "prayer reminder spoken"),
            // Nobody is in voice.
            Ok(false) => {}
            Err(error) => tracing::info!(%guild, error = format!("{error:#}"), "prayer reminder not spoken"),
        }
    }
}

/// Posts the reminder where people are talking: the busiest text channels first, then the
/// server's system channel. Returns the channel it went to.
async fn write(
    ctx: &serenity::Context,
    db: &Db,
    guild: serenity::GuildId,
    reminder: &Reminder,
) -> Result<Option<serenity::ChannelId>> {
    let busiest = db.busiest_channels(guild.get(), Utc::now().timestamp())?;
    let candidates: Vec<serenity::ChannelId> = {
        let Some(cached) = ctx.cache.guild(guild) else { return Ok(None) };
        let mut candidates: Vec<serenity::ChannelId> = busiest
            .into_iter()
            .map(serenity::ChannelId::new)
            // Ordinary text channels that still exist: not threads, not the chat of a voice channel.
            .filter(|id| {
                cached
                    .channels
                    .get(id)
                    .is_some_and(|channel| matches!(channel.kind, serenity::ChannelType::Text | serenity::ChannelType::News))
            })
            .take(BUSIEST_TRIED)
            .collect();
        if let Some(system) = cached.system_channel_id.filter(|system| !candidates.contains(system)) {
            candidates.push(system);
        }
        candidates
    };

    for channel in candidates {
        let message = serenity::CreateMessage::new().embed(card(reminder));
        match channel.send_message(&ctx.http, message).await {
            Ok(_) => return Ok(Some(channel)),
            Err(error) => tracing::debug!(%guild, %channel, %error, "could not write the prayer reminder here"),
        }
    }
    Ok(None)
}

fn card(reminder: &Reminder) -> serenity::CreateEmbed {
    let (next, next_at, next_friday) = prayer::next(reminder.at.with_timezone(&Utc), reminder.city);
    serenity::CreateEmbed::new()
        .colour(BRAND_COLOUR)
        .title(format!("🕌 {} নামাজের সময় হয়েছে", reminder.prayer.bangla_of(reminder.friday)))
        .description("**নামাজ আগে।**")
        .footer(serenity::CreateEmbedFooter::new(format!(
            "{} {} · {} · next: {} {}",
            reminder.prayer.name(reminder.friday),
            prayer::clock(reminder.at),
            reminder.city.label(),
            next.name(next_friday),
            prayer::clock(next_at),
        )))
}

/// The spoken reminder: the words, a pause, salam, the words again, Khoda Hafez. Made by
/// `tools/make-namaz-voice.sh`.
fn sound(prayer: Prayer, friday: bool) -> &'static [u8] {
    match prayer {
        Prayer::Fajr => include_bytes!("../assets/voice/fajr.ogg"),
        Prayer::Dhuhr if friday => include_bytes!("../assets/voice/jummah.ogg"),
        Prayer::Dhuhr => include_bytes!("../assets/voice/dhuhr.ogg"),
        Prayer::Asr => include_bytes!("../assets/voice/asr.ogg"),
        Prayer::Maghrib => include_bytes!("../assets/voice/maghrib.ogg"),
        Prayer::Isha => include_bytes!("../assets/voice/isha.ogg"),
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;

    const GUILD: serenity::GuildId = serenity::GuildId::new(1);

    fn maghrib() -> DateTime<FixedOffset> {
        prayer::day(NaiveDate::from_ymd_opt(2026, 12, 27).unwrap(), City::Dhaka).times[3].1
    }

    fn minutes_after_maghrib(minutes: i64) -> DateTime<Utc> {
        (maghrib() + chrono::Duration::minutes(minutes)).with_timezone(&Utc)
    }

    #[test]
    fn a_server_is_reminded_once_at_each_prayer_time() {
        let db = Db::in_memory().unwrap();
        assert_eq!(due(&db, GUILD, minutes_after_maghrib(-2)).unwrap(), None);

        let reminder = due(&db, GUILD, minutes_after_maghrib(0)).unwrap().expect("it is Maghrib");
        assert_eq!((reminder.prayer, reminder.at, reminder.city), (Prayer::Maghrib, maghrib(), City::Dhaka));
        assert!(reminder.settings.reminders && reminder.settings.voice);

        // The next check, twenty seconds later, does not send it again. Nor does a restart.
        assert_eq!(due(&db, GUILD, minutes_after_maghrib(1)).unwrap(), None);
        // Isha, later that evening, is a new reminder.
        let isha = prayer::day(maghrib().date_naive(), City::Dhaka).times[4].1;
        let reminder = due(&db, GUILD, isha.with_timezone(&Utc)).unwrap().expect("it is Isha");
        assert_eq!(reminder.prayer, Prayer::Isha);
    }

    #[test]
    fn a_server_that_turned_both_off_gets_nothing() {
        let db = Db::in_memory().unwrap();
        db.set_namaz_reminders(GUILD.get(), false).unwrap();
        // Only the written reminder is off: the spoken one is still due.
        let reminder = due(&db, GUILD, minutes_after_maghrib(0)).unwrap().expect("voice is still on");
        assert!(!reminder.settings.reminders && reminder.settings.voice);

        let db = Db::in_memory().unwrap();
        db.set_namaz_reminders(GUILD.get(), false).unwrap();
        db.set_namaz_voice(GUILD.get(), false).unwrap();
        assert_eq!(due(&db, GUILD, minutes_after_maghrib(0)).unwrap(), None);
    }

    #[test]
    fn the_time_follows_the_servers_city() {
        let db = Db::in_memory().unwrap();
        db.set_namaz_city(GUILD.get(), City::Sylhet.key()).unwrap();
        // Sylhet lies east of Dhaka: its Maghrib is a few minutes earlier.
        let sylhet = prayer::day(maghrib().date_naive(), City::Sylhet).times[3].1;
        assert!(sylhet < maghrib());
        let reminder = due(&db, GUILD, sylhet.with_timezone(&Utc)).unwrap().expect("it is Maghrib in Sylhet");
        assert_eq!((reminder.prayer, reminder.city), (Prayer::Maghrib, City::Sylhet));
    }

    #[test]
    fn every_prayer_has_its_own_spoken_reminder() {
        let mut sounds: Vec<&[u8]> = Prayer::ALL.iter().map(|prayer| sound(*prayer, false)).collect();
        sounds.push(sound(Prayer::Dhuhr, true));
        for (index, one) in sounds.iter().enumerate() {
            assert!(one.starts_with(b"OggS"), "an Ogg file");
            assert!(sounds[index + 1..].iter().all(|other| other != one), "no two prayers share a file");
        }
        // Only the noon prayer changes on a Friday.
        assert_eq!(sound(Prayer::Asr, true), sound(Prayer::Asr, false));
    }
}
