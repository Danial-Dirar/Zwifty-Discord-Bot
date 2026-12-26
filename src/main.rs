//! Zwifty for Discord: YouTube music, world radio, Zwifty news and its quiz, XP levels with
//! roles and rank cards, welcome cards, prayer reminders and memes.

mod audio;
mod cards;
mod commands;
mod config;
mod confine;
mod db;
mod events;
mod gate;
mod levels;
mod namaz;
mod news;
mod prayer;
mod quiz;
mod radio;
mod text;
mod welcome;
mod xp;

use std::{io::IsTerminal as _, sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use poise::serenity_prelude as serenity;
use songbird::SerenityInit as _;

use crate::{audio::Audio, commands::PREFIX, config::Config, db::Db, radio::RadioBrowser};

pub type Error = anyhow::Error;
pub type Context<'a> = poise::Context<'a, Data, Error>;

/// Shared by every command and event.
pub struct Data {
    pub config: Config,
    pub db: Db,
    /// For Radio Browser, Facebook, avatars and the meme service.
    pub http: reqwest::Client,
    pub radio: Arc<RadioBrowser>,
    pub audio: Arc<Audio>,
    pub roles: levels::RoleGiver,
    pub quiz: quiz::Games,
}

const USER_AGENT: &str = concat!("zwifty-bot/", env!("CARGO_PKG_VERSION"));

#[tokio::main]
async fn main() -> Result<()> {
    // Colour only when a person is watching: the service log stays plain text.
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(std::io::stdout().is_terminal())
        .init();

    let config = Config::from_env()?;
    let db = Db::open(&config.database_path)?;
    let http = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .build()
        .context("cannot build the HTTP client")?;

    let mut tools = audio::Tools::detect(&config);
    // Radio streams are fetched through a gate that lets only public addresses pass.
    tools.stream_gate = Some(gate::open().await.context("cannot open the gate for radio streams")?);
    let tools = Arc::new(tools);
    for problem in tools.problems() {
        tracing::warn!("{problem}");
    }
    if config.news.is_none() {
        tracing::warn!("FB_PAGE_ID or FB_PAGE_TOKEN is not set: Zwifty news is off.");
    }

    let voice = songbird::Songbird::serenity();
    let data = Data {
        db,
        radio: Arc::new(RadioBrowser::new(http.clone())),
        http,
        audio: Arc::new(Audio::new(tools, voice.clone())),
        roles: levels::RoleGiver::default(),
        quiz: quiz::Games::default(),
        config: config.clone(),
    };

    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: commands::all(),
            // "!z play …", "!Z play …" and "!zplay …" all reach the play command; so does
            // mentioning the bot in place of the prefix.
            prefix_options: poise::PrefixFrameworkOptions {
                prefix: Some(PREFIX.into()),
                additional_prefixes: vec![poise::Prefix::Literal("!Z")],
                ..Default::default()
            },
            on_error: |error| Box::pin(on_error(error)),
            event_handler: |framework, event| {
                Box::pin(events::handle(framework.serenity_context, event, framework.user_data))
            },
            // Nothing the bot says pings anyone unless a message asks for it itself.
            allowed_mentions: Some(serenity::CreateAllowedMentions::new()),
            ..Default::default()
        })
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                tracing::info!(name = %ready.user.name, servers = ready.guilds.len(), "logged in");
                tracing::info!("add the bot to a server with: {}", invite_link(ready.application.id));
                register_commands(ctx, &data, &framework.options().commands).await?;
                start_background_work(ctx.clone(), &data);
                Ok(data)
            })
        })
        .build();

    // Servers and voice states for music, messages for XP, what the messages say so that
    // commands typed after the prefix can be read, and members so that new ones can be
    // welcomed. The last two are privileged intents: both have to be switched on for the bot in
    // the Developer Portal.
    let intents = serenity::GatewayIntents::GUILDS
        | serenity::GatewayIntents::GUILD_VOICE_STATES
        | serenity::GatewayIntents::GUILD_MESSAGES
        | serenity::GatewayIntents::MESSAGE_CONTENT
        | serenity::GatewayIntents::GUILD_MEMBERS;

    let mut client = serenity::ClientBuilder::new(&config.discord_token, intents)
        .framework(framework)
        .register_songbird_with(voice)
        .await
        .context("cannot create the Discord client")?;

    let shards = client.shard_manager.clone();
    tokio::spawn(async move {
        wait_for_stop_signal().await;
        tracing::info!("stopping");
        shards.shutdown_all().await;
    });

    let Err(error) = client.start().await else { return Ok(()) };
    let refused = matches!(&error, serenity::Error::Gateway(serenity::GatewayError::InvalidAuthentication))
        || error.to_string().contains("401");
    let intents_refused =
        matches!(&error, serenity::Error::Gateway(serenity::GatewayError::DisallowedGatewayIntents));
    let hint = if refused {
        "Discord refused the bot token. Copy it again from the Developer Portal (Bot > Reset Token) into .env."
    } else if intents_refused {
        "Discord does not let the bot read messages or see new members yet: the !z commands and the welcome cards need that. In the Developer Portal open the application, then Bot > Privileged Gateway Intents, switch on Message Content Intent and Server Members Intent, save, and start again."
    } else {
        "the connection to Discord ended with an error"
    };
    // A service manager starts the bot again within seconds, and these two refusals do not go
    // away by themselves. Discord withdraws the token of a bot that logs in more than 1000
    // times a day, so as a service wait before giving up.
    if (refused || intents_refused) && !std::io::stdout().is_terminal() {
        tracing::error!("{hint} Trying again in {} minutes.", SETUP_FAULT_WAIT.as_secs() / 60);
        tokio::select! {
            _ = tokio::time::sleep(SETUP_FAULT_WAIT) => {}
            _ = wait_for_stop_signal() => {}
        }
    }
    Err(anyhow::Error::new(error).context(hint))
}

/// How long a service waits before it ends after Discord refused the token or the intents.
const SETUP_FAULT_WAIT: Duration = Duration::from_secs(600);

/// View Channels, Send Messages (also in threads), Embed Links, Attach Files, Read Message
/// History, Connect, Speak, and Manage Roles for the level roles: what the commands need, and
/// no more.
const INVITE_PERMISSIONS: u64 =
    1 << 10 | 1 << 11 | 1 << 38 | 1 << 14 | 1 << 15 | 1 << 16 | 1 << 20 | 1 << 21 | 1 << 28;

fn invite_link(application: serenity::ApplicationId) -> String {
    format!(
        "https://discord.com/oauth2/authorize?client_id={application}&scope=bot+applications.commands&permissions={INVITE_PERMISSIONS}"
    )
}

async fn register_commands(
    ctx: &serenity::Context,
    data: &Data,
    commands: &[poise::Command<Data, Error>],
) -> Result<()> {
    match data.config.dev_guild_id {
        // Not fatal: before the bot has been added to the test server this cannot work, and
        // the typed commands do not depend on it.
        Some(guild) => match poise::builtins::register_in_guild(ctx, commands, serenity::GuildId::new(guild)).await {
            Ok(()) => tracing::info!(guild, count = commands.len(), "slash commands registered in the test server"),
            Err(error) => tracing::warn!(
                guild,
                %error,
                "could not register slash commands in the test server. Is the bot in it? Open the link above to add it: they are registered as soon as it joins. Commands typed after {PREFIX} work without this."
            ),
        },
        None => {
            poise::builtins::register_globally(ctx, commands).await?;
            tracing::info!(count = commands.len(), "slash commands registered for every server (new ones can take an hour to appear)");
        }
    }
    Ok(())
}

/// The news watcher and the prayer reminders.
fn start_background_work(ctx: serenity::Context, data: &Data) {
    if let Some(news_config) = data.config.news.clone() {
        tokio::spawn(news::run(ctx.http.clone(), data.http.clone(), news_config, data.db.clone()));
    }
    tokio::spawn(namaz::run(ctx, data.db.clone(), data.audio.clone()));
}

async fn on_error(error: poise::FrameworkError<'_, Data, Error>) {
    match error {
        poise::FrameworkError::Setup { error, .. } => {
            tracing::error!(error = format!("{error:#}"), "startup failed");
            std::process::exit(1);
        }
        // What went wrong goes to the member who ran the command, and only to them.
        poise::FrameworkError::Command { error, ctx, .. } => {
            tracing::info!(command = %ctx.command().qualified_name, error = format!("{error:#}"), "command failed");
            let reply = poise::CreateReply::default().content(format!("{error}")).ephemeral(true);
            if let Err(error) = ctx.send(reply).await {
                tracing::debug!(%error, "could not report a command error");
            }
        }
        // "!z radio" without saying what the radio should do.
        poise::FrameworkError::SubcommandRequired { ctx, .. } => {
            let command = ctx.command();
            let choices: Vec<String> =
                command.subcommands.iter().map(|sub| format!("`{PREFIX} {} {}`", command.name, sub.name)).collect();
            let reply = poise::CreateReply::default().content(format!("Say which: {}.", choices.join(", "))).ephemeral(true);
            if let Err(error) = ctx.send(reply).await {
                tracing::debug!(%error, "could not list the subcommands");
            }
        }
        // The prefix, followed by something that is not a command.
        poise::FrameworkError::UnknownCommand { msg, content_start, framework, .. } => {
            let typed = msg.content.get(usize::from(content_start)..).unwrap_or_default();
            let answer = match typed.split_whitespace().next() {
                // The prefix and nothing else: show what there is.
                None => serenity::CreateMessage::new().embed(commands::help_card()),
                Some(word) if typed.starts_with(char::is_whitespace) => serenity::CreateMessage::new().content(format!(
                    "There is no command **{}**. `{PREFIX} help` lists them all.",
                    text::clean(word, 40)
                )),
                // "!zoo": a word that only starts like the prefix, and is not meant for the bot.
                Some(_) => return,
            };
            let answer = answer.allowed_mentions(serenity::CreateAllowedMentions::new());
            if let Err(error) = msg.channel_id.send_message(framework.serenity_context, answer).await {
                tracing::debug!(%error, "could not answer an unknown command");
            }
        }
        other => {
            if let Err(error) = poise::builtins::on_error(other).await {
                tracing::warn!(%error, "error while handling an error");
            }
        }
    }
}

/// Ctrl-C, or the service manager's polite stop.
async fn wait_for_stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
                return;
            }
            Err(error) => tracing::warn!(%error, "cannot listen for the stop signal"),
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
