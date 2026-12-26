//! World radio: any station in the Radio Browser directory, straight into a voice channel.

use std::time::Duration;

use anyhow::{Context as _, bail};
use poise::serenity_prelude as serenity;

use super::{PREFIX, Words, card, guild_id, send_card, whisper};
use crate::{
    Context, Data, Error,
    audio::{Asked, TrackInfo},
    radio::{Search, Station, looks_like_uuid},
    text::{clean, truncate},
};

/// The ID of the pick-a-station menu under `radio top`.
pub const PICK_MENU: &str = "radio:pick";
/// Discord waits three seconds for suggestions; stay well inside that.
const SUGGEST_TIMEOUT: Duration = Duration::from_millis(2_200);
const SEARCH_TIMEOUT: Duration = Duration::from_secs(8);
/// The longest genre that is searched for, in characters.
const GENRE_LENGTH: usize = 40;

/// Radio stations from around the world.
#[poise::command(slash_command, prefix_command, guild_only, subcommands("play", "top", "stop"), subcommand_required)]
pub async fn radio(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

async fn suggest_station(ctx: Context<'_>, partial: &str) -> serenity::CreateAutocompleteResponse {
    let search = Search { name: Some(partial), limit: 20, ..Default::default() };
    let stations = ctx.data().radio.search(search, SUGGEST_TIMEOUT).await.unwrap_or_default();
    let choices = stations
        .into_iter()
        .map(|station| {
            let label = match station.summary() {
                summary if summary.is_empty() => station.display_name(),
                summary => format!("{} ({summary})", station.display_name()),
            };
            serenity::AutocompleteChoice::new(truncate(&label, 100), station.stationuuid)
        })
        .collect();
    serenity::CreateAutocompleteResponse::new().set_choices(choices)
}

/// Play a radio station by name. As a slash command it suggests stations while you type.
#[poise::command(slash_command, prefix_command, guild_only, broadcast_typing)]
pub async fn play(
    ctx: Context<'_>,
    #[description = "Station name, for example BBC World Service"]
    #[autocomplete = "suggest_station"]
    #[rest]
    station: Words,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    ctx.defer().await?;
    let data = ctx.data();
    let station = station.0;

    // A pick from the list arrives as the station's ID; typed text is searched for.
    let found = if looks_like_uuid(station.trim()) {
        data.radio.by_uuid(station.trim()).await?
    } else {
        let search = Search { name: Some(&station), limit: 1, ..Default::default() };
        data.radio.search(search, SEARCH_TIMEOUT).await?.into_iter().next()
    };
    let Some(found) = found else {
        bail!("No working station found for that. `{PREFIX} radio top` lists popular ones.");
    };

    let embed = tune_in(ctx.serenity_context(), data, guild, ctx.author().id, ctx.channel_id(), &found).await?;
    send_card(ctx, embed).await
}

/// Sorts out what was asked of `radio top`: a two-letter word first is a country code, anything
/// else belongs to the genre. So `BD`, `jazz`, `GB classic rock` and `classic rock` all work
/// when typed after the prefix.
fn country_and_genre(first: Option<String>, rest: Option<String>) -> (Option<String>, Option<String>) {
    let is_code = |word: &str| word.len() == 2 && word.chars().all(|c| c.is_ascii_alphabetic());
    let (country, genre) = match first {
        Some(first) if is_code(first.trim()) => (Some(first.trim().to_uppercase()), rest),
        Some(first) => (None, Some(format!("{first} {}", rest.unwrap_or_default()))),
        None => (None, rest),
    };
    let genre = genre
        .map(|genre| truncate(&genre.split_whitespace().collect::<Vec<_>>().join(" "), GENRE_LENGTH))
        .filter(|genre| !genre.is_empty());
    (country, genre)
}

/// List the most listened stations, for a country or a genre if you like.
#[poise::command(slash_command, prefix_command, guild_only, broadcast_typing)]
pub async fn top(
    ctx: Context<'_>,
    #[description = "Two-letter country code, for example BD, GB, US, JP"]
    #[min_length = 2]
    #[max_length = 2]
    country: Option<String>,
    #[description = "Genre, for example news, jazz, rock, classical"]
    #[max_length = 40]
    #[rest]
    genre: Option<Words>,
) -> Result<(), Error> {
    let (country, genre) = country_and_genre(country, genre.map(|words| words.0));
    ctx.defer().await?;
    let search = Search { name: None, country_code: country.as_deref(), tag: genre.as_deref(), limit: 10 };
    let stations = ctx.data().radio.search(search, SEARCH_TIMEOUT).await?;
    if stations.is_empty() {
        return whisper(
            ctx,
            "No stations found for that. Try a two-letter country code (`BD`, `GB`) or another genre (`news`, `jazz`).",
        )
        .await;
    }

    let mut title = "Most listened stations".to_owned();
    if let Some(genre) = &genre {
        title.push_str(&format!(" · {}", clean(genre, GENRE_LENGTH)));
    }
    if let Some(code) = &country {
        title.push_str(&format!(" · {code}"));
    }
    let lines: Vec<String> = stations
        .iter()
        .enumerate()
        .map(|(index, station)| {
            format!("`{:>2}` **{}**  {}", index + 1, clean(&station.display_name(), 60), clean(&station.summary(), 70))
        })
        .collect();
    let options = stations
        .iter()
        .map(|station| {
            let mut option =
                serenity::CreateSelectMenuOption::new(truncate(&station.display_name(), 100), &station.stationuuid);
            let summary = station.summary();
            if !summary.is_empty() {
                option = option.description(truncate(&summary, 100));
            }
            option
        })
        .collect();
    let menu = serenity::CreateSelectMenu::new(PICK_MENU, serenity::CreateSelectMenuKind::String { options })
        .placeholder("Pick a station to play");

    ctx.send(
        poise::CreateReply::default()
            .embed(card().title(title).description(lines.join("\n")))
            .components(vec![serenity::CreateActionRow::SelectMenu(menu)]),
    )
    .await?;
    Ok(())
}

/// Turn the radio off.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn stop(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    data.audio.controls(ctx.serenity_context(), guild, ctx.author().id, ctx.channel_id()).await?;
    if data.audio.stop_radio(guild) {
        ctx.say("Radio off.").await?;
    } else {
        whisper(ctx, "The radio was not on.").await?;
    }
    Ok(())
}

/// Joins the member's voice channel and plays the station. Returns the card to show.
pub async fn tune_in(
    ctx: &serenity::Context,
    data: &Data,
    guild: serenity::GuildId,
    user: serenity::UserId,
    text_channel: serenity::ChannelId,
    station: &Station,
) -> Result<serenity::CreateEmbed, Error> {
    // Before the bot joins: a station whose address leaves the public internet is not played.
    let stream = crate::radio::public_stream_url(crate::USER_AGENT, station.stream_url()).await?;
    let call = data.audio.join(ctx, guild, user, text_channel).await?;
    let volume = f32::from(data.db.volume(guild.get())?) / 100.0;
    let summary = station.summary();
    let homepage = Some(station.homepage.trim()).filter(|h| h.starts_with("http://") || h.starts_with("https://"));
    // Discord shows no SVG pictures, and only fetches https ones.
    let logo = Some(station.favicon.trim())
        .filter(|f| f.starts_with("https://") && !f.to_ascii_lowercase().ends_with(".svg"))
        .map(str::to_owned);

    let info = TrackInfo {
        title: station.display_name(),
        url: homepage.unwrap_or("https://www.radio-browser.info").to_owned(),
        duration: None,
        author: Some(summary.clone()).filter(|s| !s.is_empty()),
        thumbnail: logo.clone(),
        live: true,
    };
    data.audio.play_radio(&ctx.http, guild, &call, info, &stream, Asked { by: user, volume }).await;

    // Radio Browser ranks stations by plays and asks apps to report them.
    let radio = data.radio.clone();
    let uuid = station.stationuuid.clone();
    tokio::spawn(async move { radio.count_click(&uuid).await });

    let mut embed = card().title("Radio on").description(match homepage {
        Some(homepage) => format!("**[{}]({homepage})**", clean(&station.display_name(), 80)),
        None => format!("**{}**", clean(&station.display_name(), 80)),
    });
    if !summary.is_empty() {
        embed = embed.field("About", clean(&summary, 200), false);
    }
    if !station.country.trim().is_empty() {
        embed = embed.field("Country", clean(&station.country, 80), true);
    }
    if !station.language.trim().is_empty() {
        embed = embed.field("Language", clean(&station.language, 80), true);
    }
    if let Some(logo) = logo {
        embed = embed.thumbnail(logo);
    }
    Ok(embed.footer(serenity::CreateEmbedFooter::new(format!(
        "Stations from radio-browser.info · {PREFIX} radio stop turns it off"
    ))))
}

/// A member picked a station in the menu under `radio top`.
pub async fn on_pick(
    ctx: &serenity::Context,
    data: &Data,
    interaction: &serenity::ComponentInteraction,
) -> Result<(), Error> {
    let serenity::ComponentInteractionDataKind::StringSelect { values } = &interaction.data.kind else {
        return Ok(());
    };
    let (Some(uuid), Some(guild)) = (values.first(), interaction.guild_id) else { return Ok(()) };
    // Joining and starting the stream can take longer than Discord's three seconds.
    interaction.defer(&ctx.http).await?;

    let outcome = async {
        let station = data.radio.by_uuid(uuid).await?.context("That station is not working right now.")?;
        tune_in(ctx, data, guild, interaction.user.id, interaction.channel_id, &station).await
    }
    .await;

    let followup = match outcome {
        Ok(embed) => serenity::CreateInteractionResponseFollowup::new().embed(embed),
        Err(error) => serenity::CreateInteractionResponseFollowup::new().content(format!("{error}")).ephemeral(true),
    };
    interaction.create_followup(&ctx.http, followup).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::country_and_genre;

    fn sorted(first: Option<&str>, rest: Option<&str>) -> (Option<String>, Option<String>) {
        country_and_genre(first.map(str::to_owned), rest.map(str::to_owned))
    }

    #[test]
    fn a_two_letter_word_is_a_country_and_the_rest_a_genre() {
        let some = |text: &str| Some(text.to_owned());
        assert_eq!(sorted(None, None), (None, None));
        assert_eq!(sorted(Some("bd"), None), (some("BD"), None));
        assert_eq!(sorted(Some("GB"), Some("classic  rock")), (some("GB"), some("classic rock")));
        assert_eq!(sorted(Some("jazz"), None), (None, some("jazz")));
        assert_eq!(sorted(Some("classic"), Some("rock")), (None, some("classic rock")));
        assert_eq!(sorted(None, Some("news")), (None, some("news")));
        assert_eq!(sorted(Some("12"), None), (None, some("12")));
        assert_eq!(sorted(Some("  "), None), (None, None));
        let (_, long) = sorted(Some(&"x".repeat(90)), None);
        assert_eq!(long.unwrap().chars().count(), 40);
    }
}
