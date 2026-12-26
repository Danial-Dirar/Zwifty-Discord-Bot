//! Commands. Each one works typed in chat after the prefix (`!z play …`) and as a slash command
//! (`/play`). One file per feature; add a new feature by adding a file and listing its commands
//! in [`all`].

mod fun;
mod general;
mod music;
mod namaz;
mod news;
pub mod quiz;
pub mod radio;
mod welcome;
mod xp;

use anyhow::Context as _;
use poise::serenity_prelude as serenity;

pub use general::help_card;

use crate::{Context, Data, Error, news::BRAND_COLOUR};

/// What members type before a command: `!z play …`. Hints in the bot's answers use it too.
pub const PREFIX: &str = "!z";

/// Whether a message starts with the prefix, in small or capital letters.
pub fn starts_with_prefix(content: &str) -> bool {
    content.get(..PREFIX.len()).is_some_and(|start| start.eq_ignore_ascii_case(PREFIX))
}

/// Everything typed after a command name, as one piece of text: the song in
/// `!z play never gonna give you up`.
#[derive(Debug, Clone)]
pub struct Words(pub String);

impl std::str::FromStr for Words {
    type Err = NoWords;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim() {
            "" => Err(NoWords),
            text => Ok(Self(text.to_owned())),
        }
    }
}

/// As a slash command option it is plain text.
#[async_trait::async_trait]
impl poise::SlashArgument for Words {
    async fn extract(
        ctx: &serenity::Context,
        interaction: &serenity::CommandInteraction,
        value: &serenity::ResolvedValue<'_>,
    ) -> Result<Self, poise::SlashArgError> {
        let text = String::extract(ctx, interaction, value).await?;
        Ok(Self(text.trim().to_owned()))
    }

    fn create(builder: serenity::CreateCommandOption) -> serenity::CreateCommandOption {
        String::create(builder)
    }
}

#[derive(Debug)]
pub struct NoWords;

impl std::fmt::Display for NoWords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("nothing was written after the command")
    }
}

impl std::error::Error for NoWords {}

/// On or off, for commands that switch something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum Switch {
    #[name = "on"]
    #[name = "yes"]
    #[name = "true"]
    On,
    #[name = "off"]
    #[name = "no"]
    #[name = "false"]
    Off,
}

pub fn all() -> Vec<poise::Command<Data, Error>> {
    vec![
        // Music
        music::play(),
        music::pause(),
        music::resume(),
        music::skip(),
        music::stop(),
        music::queue(),
        music::nowplaying(),
        music::volume(),
        music::shuffle(),
        music::repeat(),
        music::remove(),
        music::leave(),
        // Radio
        radio::radio(),
        // News
        news::news(),
        // News quiz
        quiz::quiz(),
        quiz::quiztop(),
        // Levels
        xp::rank(),
        xp::leaderboard(),
        xp::levelups(),
        xp::levelrole(),
        // Welcome cards
        welcome::welcome(),
        // Prayer times
        namaz::namaz(),
        // Fun
        fun::meme(),
        // General
        general::help(),
        general::ping(),
    ]
}

/// An empty card in the Zwifty colour.
pub fn card() -> serenity::CreateEmbed {
    serenity::CreateEmbed::new().colour(BRAND_COLOUR)
}

async fn send_card(ctx: Context<'_>, embed: serenity::CreateEmbed) -> Result<(), Error> {
    ctx.send(poise::CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// A short answer. After a slash command only the member who ran it sees it; after a typed
/// command it is an ordinary message, because Discord cannot hide those.
async fn whisper(ctx: Context<'_>, text: impl Into<String>) -> Result<(), Error> {
    ctx.send(poise::CreateReply::default().content(text).ephemeral(true)).await?;
    Ok(())
}

fn guild_id(ctx: Context<'_>) -> Result<serenity::GuildId, Error> {
    ctx.guild_id().context("This only works in a server.")
}

#[cfg(test)]
mod tests {
    use poise::ChoiceParameter as _;

    use super::*;

    /// The command a typed line reaches ("radio top"), and what is left over for it.
    fn reached(typed: &str) -> Option<(String, String)> {
        let commands = all();
        let mut path = Vec::new();
        let (_, left_over) = poise::find_command(&commands, typed, true, &mut path)?;
        let names: Vec<&str> = path.iter().map(|command| &*command.name).collect();
        Some((names.join(" "), left_over.to_owned()))
    }

    #[test]
    fn typed_lines_reach_their_command() {
        let is = |typed: &str, command: &str, left_over: &str| {
            assert_eq!(reached(typed), Some((command.to_owned(), left_over.to_owned())), "{typed}");
        };
        is("play never gonna give you up", "play", "never gonna give you up");
        is("p https://youtu.be/dQw4w9WgXcQ", "play", "https://youtu.be/dQw4w9WgXcQ");
        is("PLAY song", "play", "song");
        is("q", "queue", "");
        is("np", "nowplaying", "");
        is("vol 80", "volume", "80");
        is("loop off", "loop", "off");
        is("radio play BBC World Service", "radio play", "BBC World Service");
        is("radio top BD news", "radio top", "BD news");
        is("radio", "radio", "");
        is("news channel", "news channel", "");
        is("lb", "leaderboard", "");
        is("meme ProgrammerHumor", "meme", "ProgrammerHumor");
        assert_eq!(reached("dance"), None);
        assert_eq!(reached(""), None);
    }

    #[test]
    fn every_command_works_typed_and_as_a_slash_command() {
        fn check(command: &poise::Command<Data, Error>) {
            assert!(command.prefix_action.is_some(), "{} cannot be typed", command.name);
            assert!(command.slash_action.is_some(), "{} is not a slash command", command.name);
            command.subcommands.iter().for_each(check);
        }
        all().iter().for_each(check);
    }

    #[test]
    fn the_prefix_is_spotted_in_either_case() {
        assert!(starts_with_prefix("!z play"));
        assert!(starts_with_prefix("!Z"));
        assert!(starts_with_prefix("!zplay"));
        assert!(!starts_with_prefix("z play"));
        assert!(!starts_with_prefix("!"));
        assert!(!starts_with_prefix("হ্যালো"));
        assert!(!starts_with_prefix(""));
    }

    #[test]
    fn words_and_switches_are_read() {
        assert_eq!("  never gonna  ".parse::<Words>().unwrap().0, "never gonna");
        assert!("   ".parse::<Words>().is_err());
        assert_eq!(Switch::from_name("ON"), Some(Switch::On));
        assert_eq!(Switch::from_name("no"), Some(Switch::Off));
        assert_eq!(Switch::from_name("maybe"), None);
    }
}
