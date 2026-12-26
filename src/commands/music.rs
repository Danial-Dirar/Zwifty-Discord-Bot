//! Music from YouTube: a queue per server.

use std::time::Duration;

use anyhow::bail;
use poise::serenity_prelude as serenity;
use rand::seq::SliceRandom;
use songbird::tracks::{LoopState, TrackHandle};

use super::{PREFIX, Switch, Words, card, guild_id, send_card, whisper};
use crate::{
    Context, Error,
    audio::{self, Asked, Kind, PlayRequest, SharedCall, TrackMeta},
    text::{clean, clock},
};

fn link(meta: &TrackMeta) -> String {
    format!("[{}]({})", clean(&meta.info.title, 80), meta.info.url)
}

fn length(meta: &TrackMeta) -> String {
    match (meta.info.live, meta.info.duration) {
        (true, _) => "live".to_owned(),
        (false, Some(duration)) => clock(duration),
        (false, None) => "?".to_owned(),
    }
}

/// The call, after checking the member sits in the bot's voice channel.
async fn controls(ctx: Context<'_>) -> Result<(serenity::GuildId, SharedCall), Error> {
    let guild = guild_id(ctx)?;
    let call = ctx.data().audio.controls(ctx.serenity_context(), guild, ctx.author().id, ctx.channel_id()).await?;
    Ok((guild, call))
}

/// What is playing: the radio station, or the head of the queue.
async fn current(ctx: Context<'_>, guild: serenity::GuildId, call: &SharedCall) -> Option<TrackHandle> {
    match ctx.data().audio.radio(guild).await {
        Some(radio) => Some(radio),
        None => call.lock().await.queue().current(),
    }
}

/// Play a YouTube link or playlist, or search YouTube by song name.
#[poise::command(slash_command, prefix_command, guild_only, aliases("p"), broadcast_typing)]
pub async fn play(
    ctx: Context<'_>,
    #[description = "A YouTube link, or the name of a song"]
    #[rest]
    song: Words,
) -> Result<(), Error> {
    let request = PlayRequest::parse(&song.0)?;
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    // Looking a song up takes a few seconds: tell Discord an answer is coming.
    ctx.defer().await?;

    let call = data.audio.join(ctx.serenity_context(), guild, ctx.author().id, ctx.channel_id()).await?;
    let tracks = audio::lookup(&data.audio.tools, &request).await?;
    let volume = f32::from(data.db.volume(guild.get())?) / 100.0;

    let count = tracks.len();
    let first = TrackMeta { info: tracks[0].clone(), kind: Kind::YouTube, requester: ctx.author().id };
    let known_length: Duration = tracks.iter().filter_map(|t| t.duration).sum();
    let asked = Asked { by: ctx.author().id, volume };
    let position = data.audio.enqueue(&ctx.serenity_context().http, guild, &call, tracks, asked).await;

    let mut embed = card();
    if count == 1 {
        embed = embed
            .title(if position == 1 { "Now playing" } else { "Added to the queue" })
            .description(link(&first))
            .field("Length", length(&first), true);
        if let Some(author) = &first.info.author {
            embed = embed.field("Channel", clean(author, 60), true);
        }
        if position > 1 {
            embed = embed.field("Position", position.to_string(), true);
        }
    } else {
        embed = embed
            .title(format!("Added {count} tracks to the queue"))
            .description(format!("Starting with {}", link(&first)))
            .field("Total length", clock(known_length), true)
            .field("First position", position.to_string(), true);
        if count == audio::PLAYLIST_LIMIT {
            embed = embed.footer(serenity::CreateEmbedFooter::new(format!(
                "A playlist adds at most {} tracks at a time.",
                audio::PLAYLIST_LIMIT
            )));
        }
    }
    if let Some(thumbnail) = &first.info.thumbnail {
        embed = embed.thumbnail(thumbnail);
    }
    send_card(ctx, embed).await
}

/// Pause what is playing.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn pause(ctx: Context<'_>) -> Result<(), Error> {
    let (guild, call) = controls(ctx).await?;
    let Some(track) = current(ctx, guild, &call).await else { bail!("Nothing is playing.") };
    track.pause()?;
    ctx.say(format!("Paused. `{PREFIX} resume` carries on.")).await?;
    Ok(())
}

/// Carry on after a pause.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn resume(ctx: Context<'_>) -> Result<(), Error> {
    let (guild, call) = controls(ctx).await?;
    let Some(track) = current(ctx, guild, &call).await else { bail!("Nothing is playing.") };
    track.play()?;
    ctx.say("Playing again.").await?;
    Ok(())
}

/// Skip to the next track in the queue.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn skip(ctx: Context<'_>) -> Result<(), Error> {
    let (guild, call) = controls(ctx).await?;
    if ctx.data().audio.radio(guild).await.is_some() {
        bail!("A radio station has no next track. `{PREFIX} stop` ends it, `{PREFIX} radio play` changes station.");
    }
    let queue = call.lock().await.queue().current_queue();
    let Some(skipped) = queue.first() else { bail!("Nothing is playing.") };
    let skipped = skipped.data::<TrackMeta>();
    call.lock().await.queue().skip()?;
    let next = match queue.get(1) {
        Some(next) => format!("Next: {}", link(&next.data::<TrackMeta>())),
        None => "The queue is empty now.".to_owned(),
    };
    ctx.say(format!("Skipped **{}**. {next}", clean(&skipped.info.title, 80))).await?;
    Ok(())
}

/// Stop playing and empty the queue.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn stop(ctx: Context<'_>) -> Result<(), Error> {
    let (guild, call) = controls(ctx).await?;
    if ctx.data().audio.stop_all(guild, &call).await {
        ctx.say("Stopped, and the queue is empty.").await?;
    } else {
        whisper(ctx, "Nothing was playing.").await?;
    }
    Ok(())
}

/// Show what is playing and what comes next.
#[poise::command(slash_command, prefix_command, guild_only, aliases("q"))]
pub async fn queue(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    if let Some(radio) = data.audio.radio(guild).await {
        let meta = radio.data::<TrackMeta>();
        return send_card(ctx, card().title("Radio").description(format!("On air: {}", link(&meta)))).await;
    }
    let tracks: Vec<TrackHandle> = match data.audio.songbird.get(guild) {
        Some(call) => call.lock().await.queue().current_queue(),
        None => Vec::new(),
    };
    let Some(playing) = tracks.first() else {
        return whisper(ctx, format!("The queue is empty. `{PREFIX} play` adds a song.")).await;
    };

    let now = playing.data::<TrackMeta>();
    let mut lines = vec![format!("**Now:** {} · {}", link(&now), length(&now))];
    for (index, track) in tracks.iter().enumerate().skip(1).take(10) {
        let meta = track.data::<TrackMeta>();
        lines.push(format!("`{}` {} · {}", index + 1, link(&meta), length(&meta)));
    }
    if tracks.len() > 11 {
        lines.push(format!("…and {} more", tracks.len() - 11));
    }
    let total: Duration = tracks.iter().filter_map(|t| t.data::<TrackMeta>().info.duration).sum();
    let footer = format!("{} in the queue · {} in all", plural(tracks.len(), "track"), clock(total));
    send_card(ctx, card().title("Queue").description(lines.join("\n")).footer(serenity::CreateEmbedFooter::new(footer)))
        .await
}

/// Show the track or station playing now.
#[poise::command(slash_command, prefix_command, guild_only, aliases("np"))]
pub async fn nowplaying(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    let Some(call) = data.audio.songbird.get(guild) else { bail!("Nothing is playing.") };
    let Some(track) = current(ctx, guild, &call).await else { bail!("Nothing is playing.") };
    let meta = track.data::<TrackMeta>();
    let state = track.get_info().await?;

    let progress = match (meta.kind, meta.info.duration) {
        (Kind::Radio, _) => format!("On air for {}", clock(state.play_time)),
        (Kind::YouTube, Some(total)) => format!("{} / {}", clock(state.position), clock(total)),
        (Kind::YouTube, None) => format!("{} · live", clock(state.position)),
    };
    let mut embed = card()
        .title(if meta.kind == Kind::Radio { "Radio" } else { "Now playing" })
        .description(link(&meta))
        .field("Progress", progress, true)
        .field("Asked by", format!("<@{}>", meta.requester), true)
        .field("Volume", format!("{}%", (state.volume * 100.0).round()), true);
    if let Some(author) = &meta.info.author {
        embed = embed.field(if meta.kind == Kind::Radio { "About" } else { "Channel" }, clean(author, 80), false);
    }
    if let Some(thumbnail) = &meta.info.thumbnail {
        embed = embed.thumbnail(thumbnail);
    }
    send_card(ctx, embed).await
}

/// Show the volume, or set it (100 is normal).
#[poise::command(slash_command, prefix_command, guild_only, aliases("vol"))]
pub async fn volume(
    ctx: Context<'_>,
    #[description = "0 to 200 percent"]
    #[min = 0]
    #[max = 200]
    percent: Option<u16>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    let Some(percent) = percent else {
        return whisper(ctx, format!("Volume is at {}%.", data.db.volume(guild.get())?)).await;
    };
    let (_, call) = controls(ctx).await?;
    let percent = percent.min(200);
    data.db.set_volume(guild.get(), percent)?;
    data.audio.set_volume(guild, &call, f32::from(percent) / 100.0).await;
    ctx.say(format!("Volume set to {percent}%.")).await?;
    Ok(())
}

/// Put the waiting tracks in a random order.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn shuffle(ctx: Context<'_>) -> Result<(), Error> {
    let (_, call) = controls(ctx).await?;
    let waiting = call.lock().await.queue().modify_queue(|tracks| {
        // The first track is playing: it stays where it is.
        let waiting = tracks.make_contiguous().get_mut(1..).unwrap_or_default();
        waiting.shuffle(&mut rand::rng());
        waiting.len()
    });
    if waiting < 2 {
        bail!("There is nothing to shuffle: fewer than two tracks are waiting.");
    }
    ctx.say(format!("Shuffled {waiting} waiting tracks.")).await?;
    Ok(())
}

/// Repeat the current track: on, off, or the other way round when left empty.
#[poise::command(slash_command, prefix_command, guild_only, rename = "loop")]
pub async fn repeat(
    ctx: Context<'_>,
    #[description = "On repeats the current track; off plays on through the queue"] switch: Option<Switch>,
) -> Result<(), Error> {
    let (guild, call) = controls(ctx).await?;
    if ctx.data().audio.radio(guild).await.is_some() {
        bail!("A radio station plays on by itself.");
    }
    let Some(track) = call.lock().await.queue().current() else { bail!("Nothing is playing.") };
    let meta = track.data::<TrackMeta>();
    if meta.info.live {
        bail!("A live stream cannot be repeated.");
    }
    let was_looping = matches!(track.get_info().await?.loops, LoopState::Infinite);
    let on = match switch {
        Some(switch) => switch == Switch::On,
        None => !was_looping,
    };
    if on {
        track.enable_loop()?;
        ctx.say(format!("Repeating **{}**. `{PREFIX} loop off` ends it.", clean(&meta.info.title, 80))).await?;
    } else {
        track.disable_loop()?;
        ctx.say(if was_looping { "Repeat is off." } else { "Repeat was already off." }).await?;
    }
    Ok(())
}

/// Take one waiting track out of the queue.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn remove(
    ctx: Context<'_>,
    #[description = "Its number in the queue (2 or higher)"]
    #[min = 2]
    position: u32,
) -> Result<(), Error> {
    let (_, call) = controls(ctx).await?;
    if position < 2 {
        bail!("Number 1 is playing: use `{PREFIX} skip` for that one.");
    }
    let Some(removed) = call.lock().await.queue().dequeue(position as usize - 1) else {
        bail!("There is no track number {position} in the queue.");
    };
    let meta = removed.data::<TrackMeta>();
    let _ = removed.stop();
    ctx.say(format!("Removed **{}** from the queue.", clean(&meta.info.title, 80))).await?;
    Ok(())
}

/// Stop everything and leave the voice channel.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn leave(ctx: Context<'_>) -> Result<(), Error> {
    let (guild, _) = controls(ctx).await?;
    ctx.data().audio.leave(guild).await;
    ctx.say("Left the voice channel.").await?;
    Ok(())
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 { format!("1 {word}") } else { format!("{count} {word}s") }
}
