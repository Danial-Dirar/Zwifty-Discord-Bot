//! Levels: members earn XP by chatting, and a server can give a role for a level.

use anyhow::{Context as _, bail};
use poise::serenity_prelude::{self as serenity, Mentionable as _};

use super::{PREFIX, Switch, card, guild_id, send_card, whisper};
use crate::{
    Context, Error,
    cards::{self, RankCard},
    text::clean,
    xp,
};

/// The highest level a role can be tied to. Level 100 takes about 1.9 million XP.
const TOP_LEVEL: u32 = 500;

/// Permissions that let a member run, change or moderate a server. A role that carries one of
/// them becomes a reward for chatting only when an administrator says so.
const POWERFUL: serenity::Permissions = serenity::Permissions::from_bits_truncate(
    serenity::Permissions::ADMINISTRATOR.bits()
        | serenity::Permissions::MANAGE_GUILD.bits()
        | serenity::Permissions::MANAGE_ROLES.bits()
        | serenity::Permissions::MANAGE_CHANNELS.bits()
        | serenity::Permissions::MANAGE_WEBHOOKS.bits()
        | serenity::Permissions::MANAGE_MESSAGES.bits()
        | serenity::Permissions::MANAGE_THREADS.bits()
        | serenity::Permissions::MANAGE_NICKNAMES.bits()
        | serenity::Permissions::MANAGE_GUILD_EXPRESSIONS.bits()
        | serenity::Permissions::MANAGE_EVENTS.bits()
        | serenity::Permissions::KICK_MEMBERS.bits()
        | serenity::Permissions::BAN_MEMBERS.bits()
        | serenity::Permissions::MODERATE_MEMBERS.bits()
        | serenity::Permissions::MUTE_MEMBERS.bits()
        | serenity::Permissions::DEAFEN_MEMBERS.bits()
        | serenity::Permissions::MOVE_MEMBERS.bits()
        | serenity::Permissions::VIEW_AUDIT_LOG.bits()
        | serenity::Permissions::MENTION_EVERYONE.bits(),
);

/// The member who asks for a level role, as far as the server's ranks go.
struct Asker {
    owner: bool,
    administrator: bool,
    /// Manage Roles for the whole server. The same switch on one channel only means "manage
    /// this channel's permissions", and does not count.
    manage_roles: bool,
    /// The position of the member's highest role.
    highest: u16,
}

/// Why a member has no say over level roles at all, if they have none.
fn no_say(asker: &Asker) -> Option<&'static str> {
    (!(asker.owner || asker.administrator || asker.manage_roles))
        .then_some("Level roles are for members who have **Manage Roles** in the whole server, not in one channel only.")
}

/// Who is asking. Nothing is decided without the member's own roles.
async fn asker(ctx: Context<'_>) -> Result<Asker, Error> {
    let asking = ctx.author_member().await.context("I cannot see your roles in this server. Try again in a moment.")?;
    let cached = ctx.guild().context("I do not know this server yet. Try again in a moment.")?;
    let permissions = cached.member_permissions(&asking);
    Ok(Asker {
        owner: cached.owner_id == asking.user.id,
        administrator: permissions.administrator(),
        manage_roles: permissions.manage_roles(),
        highest: asking.roles.iter().filter_map(|id| cached.roles.get(id)).map(|held| held.position).max().unwrap_or(0),
    })
}

/// Why a member may not turn a role into a reward, if they may not.
///
/// Whoever sets a level role can then earn it by chatting, so the rule is Discord's own rule for
/// giving a role by hand: only roles below your highest one. Without it, a member who may
/// manage roles could have the bot hand them a role above their own.
fn refusal(asker: &Asker, role_position: u16, role_permissions: serenity::Permissions) -> Option<&'static str> {
    if asker.owner {
        return None;
    }
    if let Some(reason) = no_say(asker) {
        return Some(reason);
    }
    if asker.highest <= role_position {
        return Some("is not below your own highest role, so you cannot make it a reward. Someone above it can.");
    }
    if role_permissions.intersects(POWERFUL) && !asker.administrator {
        return Some("comes with moderation or management permissions. Only an administrator can make such a role a reward.");
    }
    None
}

/// Show your level, or another member's.
#[poise::command(slash_command, prefix_command, guild_only, broadcast_typing)]
pub async fn rank(
    ctx: Context<'_>,
    #[description = "Whose level to show (yours when left empty)"] member: Option<serenity::User>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let user = member.as_ref().unwrap_or_else(|| ctx.author());
    if user.bot {
        return whisper(ctx, "Bots do not earn XP.").await;
    }
    let Some(stats) = ctx.data().db.member_xp(guild.get(), user.id.get())? else {
        let who = if user.id == ctx.author().id { "You have" } else { "That member has" };
        return whisper(ctx, format!("{who} no XP yet. Chatting in the server earns it.")).await;
    };

    let progress = xp::progress(stats.xp);
    ctx.defer().await?;
    let avatar = cards::download_avatar(&ctx.data().http, user).await;
    let name = user.display_name().to_owned();
    let drawn = tokio::task::spawn_blocking(move || {
        RankCard {
            name: &name,
            avatar: avatar.as_deref(),
            level: progress.level,
            rank: stats.rank,
            xp_into_level: progress.into_level,
            level_size: progress.level_size,
            total_xp: stats.xp,
        }
        .png()
    })
    .await;
    match drawn {
        Ok(Ok(png)) => {
            let picture = serenity::CreateAttachment::bytes(png, cards::RANK_FILE);
            ctx.send(poise::CreateReply::default().attachment(picture)).await?;
            return Ok(());
        }
        // The numbers are still worth showing when the picture cannot be drawn.
        Ok(Err(error)) => tracing::warn!(error = format!("{error:#}"), "could not draw a rank card"),
        Err(error) => tracing::warn!(%error, "drawing a rank card was interrupted"),
    }

    let embed = card()
        .author(serenity::CreateEmbedAuthor::new(user.display_name()).icon_url(user.face()))
        .title(format!("Level {}", progress.level))
        .description(format!("{}  {} / {} XP to level {}", xp::bar(progress), progress.into_level, progress.level_size, progress.level + 1))
        .field("Rank", format!("#{}", stats.rank), true)
        .field("Total XP", stats.xp.to_string(), true)
        .field("Messages counted", stats.messages.to_string(), true);
    send_card(ctx, embed).await
}

/// Show the ten members with the most XP.
#[poise::command(slash_command, prefix_command, guild_only, aliases("lb"))]
pub async fn leaderboard(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let top = ctx.data().db.leaderboard(guild.get(), 10)?;
    if top.is_empty() {
        return whisper(ctx, "Nobody has XP yet. Chatting in the server earns it.").await;
    }
    let lines: Vec<String> = top
        .iter()
        .enumerate()
        .map(|(index, (user, total))| {
            format!("`{:>2}` <@{user}> · level {} · {total} XP", index + 1, xp::level(*total))
        })
        .collect();
    send_card(ctx, card().title("Leaderboard").description(lines.join("\n"))).await
}

/// Turn the "reached level N" messages on or off, or show which it is when left empty.
#[poise::command(
    slash_command,
    prefix_command,
    guild_only,
    required_permissions = "MANAGE_GUILD",
    default_member_permissions = "MANAGE_GUILD"
)]
pub async fn levelups(
    ctx: Context<'_>,
    #[description = "On announces each new level in the channel; off keeps it quiet"] switch: Option<Switch>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    let text = match switch {
        Some(Switch::On) => {
            db.set_levelup_messages(guild.get(), true)?;
            "Level-up messages are on.".to_owned()
        }
        Some(Switch::Off) => {
            db.set_levelup_messages(guild.get(), false)?;
            "Level-up messages are off. XP is still counted.".to_owned()
        }
        None if db.levelup_messages(guild.get())? => {
            format!("Level-up messages are on. `{PREFIX} levelups off` turns them off.")
        }
        None => format!("Level-up messages are off. `{PREFIX} levelups on` turns them on."),
    };
    whisper(ctx, text).await
}

/// Roles that members get when they reach a level.
#[poise::command(
    slash_command,
    prefix_command,
    guild_only,
    subcommands("add", "remove", "list"),
    subcommand_required,
    default_member_permissions = "MANAGE_ROLES"
)]
pub async fn levelrole(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Give a role to everyone who reaches a level.
#[poise::command(slash_command, prefix_command, guild_only, required_permissions = "MANAGE_ROLES")]
pub async fn add(
    ctx: Context<'_>,
    #[description = "The level that earns the role"]
    #[min = 1]
    #[max = 500]
    level: u32,
    #[description = "The role to give"]
    #[rest]
    role: serenity::Role,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    if !(1..=TOP_LEVEL).contains(&level) {
        bail!("The level has to be between 1 and {TOP_LEVEL}.");
    }
    if role.id.get() == guild.get() || role.managed {
        bail!("**{}** cannot be given by hand: it is everyone's role, or it belongs to an app.", clean(&role.name, 60));
    }
    let asker = asker(ctx).await?;
    if let Some(reason) = no_say(&asker) {
        bail!("{reason}");
    }
    if let Some(reason) = refusal(&asker, role.position, role.permissions) {
        bail!("**{}** {reason}", clean(&role.name, 60));
    }
    // Discord lets a bot give only roles that sit below its own highest one.
    let (may_manage, above_role) = {
        let cached = ctx.guild().context("I do not know this server yet. Try again in a moment.")?;
        let me = cached.members.get(&ctx.framework().bot_id()).context("I cannot see my own roles in this server yet. Try again in a moment.")?;
        let permissions = cached.member_permissions(me);
        let highest = me.roles.iter().filter_map(|id| cached.roles.get(id)).map(|mine| mine.position).max().unwrap_or(0);
        (permissions.manage_roles() || permissions.administrator(), highest > role.position)
    };
    if !may_manage {
        bail!("I need the **Manage Roles** permission to give roles. Add it to my role in Server Settings > Roles, then try again.");
    }
    if !above_role {
        bail!(
            "My role is not above **{}**, so Discord will not let me give it. In Server Settings > Roles, drag my role above it, then try again.",
            clean(&role.name, 60)
        );
    }

    let data = ctx.data();
    data.db.set_level_role(guild.get(), u64::from(level), role.id.get())?;
    data.roles.forget_failure(guild, role.id);
    whisper(
        ctx,
        format!(
            "Done. Members who reach **level {level}** get {}. Those already past it get it with their next message.",
            role.mention()
        ),
    )
    .await
}

/// Stop giving a role for a level. Members who have the role keep it.
#[poise::command(slash_command, prefix_command, guild_only, required_permissions = "MANAGE_ROLES")]
pub async fn remove(
    ctx: Context<'_>,
    #[description = "The level whose role is no longer given"]
    #[min = 1]
    level: u32,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    if let Some(reason) = no_say(&asker(ctx).await?) {
        bail!("{reason}");
    }
    let text = if ctx.data().db.remove_level_role(guild.get(), u64::from(level))? {
        format!("Level {level} no longer gives a role. Members who have it keep it.")
    } else {
        format!("Level {level} has no role. `{PREFIX} levelrole list` shows the ones that have.")
    };
    whisper(ctx, text).await
}

/// Show which level gives which role.
#[poise::command(slash_command, prefix_command, guild_only)]
pub async fn list(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let roles = ctx.data().db.level_roles(guild.get())?;
    if roles.is_empty() {
        return whisper(ctx, format!("No level gives a role yet. Add one with `{PREFIX} levelrole add 5 @role`.")).await;
    }
    let lines: Vec<String> = roles.iter().map(|(level, role)| format!("Level **{level}** · <@&{role}>")).collect();
    send_card(ctx, card().title("Level roles").description(lines.join("\n"))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: serenity::Permissions = serenity::Permissions::SEND_MESSAGES;

    fn moderator(highest: u16) -> Asker {
        Asker { owner: false, administrator: false, manage_roles: true, highest }
    }

    #[test]
    fn manage_roles_in_one_channel_only_gives_no_say() {
        let channel_only = Asker { owner: false, administrator: false, manage_roles: false, highest: 9 };
        assert!(no_say(&channel_only).is_some());
        assert_eq!(refusal(&channel_only, 2, PLAIN), no_say(&channel_only));
        assert_eq!(no_say(&moderator(1)), None);
        assert_eq!(no_say(&Asker { owner: true, administrator: false, manage_roles: false, highest: 0 }), None);
    }

    #[test]
    fn a_member_can_reward_only_roles_below_their_own() {
        assert_eq!(refusal(&moderator(5), 4, PLAIN), None);
        assert!(refusal(&moderator(5), 5, PLAIN).is_some(), "their own highest role");
        assert!(refusal(&moderator(5), 9, PLAIN).is_some(), "a role above them");
        // An administrator is held to the same order of roles, as in Discord itself.
        let administrator = Asker { owner: false, administrator: true, manage_roles: true, highest: 5 };
        assert!(refusal(&administrator, 9, PLAIN).is_some());
        // A member with no role at all can reward nothing.
        assert!(refusal(&moderator(0), 0, PLAIN).is_some());
    }

    #[test]
    fn a_role_with_power_needs_an_administrator() {
        for power in [
            serenity::Permissions::ADMINISTRATOR,
            serenity::Permissions::MANAGE_ROLES,
            serenity::Permissions::BAN_MEMBERS,
            serenity::Permissions::MENTION_EVERYONE,
        ] {
            assert!(refusal(&moderator(5), 2, PLAIN | power).is_some(), "{power:?}");
            let administrator = Asker { owner: false, administrator: true, manage_roles: true, highest: 5 };
            assert_eq!(refusal(&administrator, 2, PLAIN | power), None, "{power:?}");
        }
    }

    #[test]
    fn the_owner_decides_freely() {
        let owner = Asker { owner: true, administrator: false, manage_roles: false, highest: 0 };
        assert_eq!(refusal(&owner, 40, serenity::Permissions::ADMINISTRATOR), None);
    }
}
