//! What a level brings: the roles a server gives for it, and the message that cheers it.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use poise::serenity_prelude::{self as serenity, Mentionable as _};

use crate::{
    Data,
    db::{Db, XpChange},
    xp,
};

/// A role that could not be given (the bot lacks Manage Roles, or the role sits above the bot's
/// own) is not tried again for this long, so a wrong setup does not mean a failed request for
/// every message.
const RETRY_AFTER: Duration = Duration::from_secs(600);

/// Gives members the roles of the levels they have reached.
#[derive(Default)]
pub struct RoleGiver {
    failed: Mutex<HashMap<(serenity::GuildId, serenity::RoleId), Instant>>,
}

/// The roles a member at `level` should have and does not: every role of that level or a lower
/// one. `level_roles` is `(level, role_id)`.
fn missing(level_roles: &[(u64, u64)], level: u64, has: &[serenity::RoleId]) -> Vec<(u64, serenity::RoleId)> {
    level_roles
        .iter()
        .filter(|(needed, _)| *needed <= level)
        .map(|(needed, role)| (*needed, serenity::RoleId::new(*role)))
        .filter(|(_, role)| !has.contains(role))
        .collect()
}

impl RoleGiver {
    /// Gives the member every level role they have earned and do not have, and returns the ones
    /// that were given. `has` is the roles the member has now.
    pub async fn give_earned(
        &self,
        http: &serenity::Http,
        db: &Db,
        guild: serenity::GuildId,
        user: serenity::UserId,
        level: u64,
        has: &[serenity::RoleId],
    ) -> Vec<serenity::RoleId> {
        let level_roles = match db.level_roles(guild.get()) {
            Ok(roles) => roles,
            Err(error) => {
                tracing::warn!(%guild, error = format!("{error:#}"), "could not read the level roles");
                return Vec::new();
            }
        };
        let mut given = Vec::new();
        for (needed, role) in missing(&level_roles, level, has) {
            if self.failed_lately(guild, role) {
                continue;
            }
            let reason = format!("Reached level {needed}");
            match http.add_member_role(guild, user, role, Some(&reason)).await {
                Ok(()) => given.push(role),
                Err(error) => {
                    tracing::warn!(
                        %guild, %role, %error,
                        "could not give a level role. The bot needs Manage Roles, and its own role must be above this one."
                    );
                    self.failed.lock().unwrap_or_else(|p| p.into_inner()).insert((guild, role), Instant::now());
                }
            }
        }
        given
    }

    fn failed_lately(&self, guild: serenity::GuildId, role: serenity::RoleId) -> bool {
        let mut failed = self.failed.lock().unwrap_or_else(|p| p.into_inner());
        match failed.get(&(guild, role)) {
            Some(at) if at.elapsed() < RETRY_AFTER => true,
            Some(_) => {
                failed.remove(&(guild, role));
                false
            }
            None => false,
        }
    }

    /// Lets a role be tried again at once: its setup was just changed.
    pub fn forget_failure(&self, guild: serenity::GuildId, role: serenity::RoleId) {
        self.failed.lock().unwrap_or_else(|p| p.into_inner()).remove(&(guild, role));
    }
}

/// Follows up on XP a member just got: gives the level roles they have earned and, when they
/// reached a new level, says so in `channel` (unless the server turned those messages off).
/// `has` is the roles the member has now.
pub async fn after_xp(
    ctx: &serenity::Context,
    data: &Data,
    guild: serenity::GuildId,
    user: serenity::UserId,
    has: &[serenity::RoleId],
    change: XpChange,
    channel: serenity::ChannelId,
) {
    let (before, after) = (xp::level(change.before), xp::level(change.after));
    let new_roles = data.roles.give_earned(&ctx.http, &data.db, guild, user, after, has).await;
    if after <= before {
        return;
    }
    match data.db.levelup_messages(guild.get()) {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            tracing::warn!(%guild, error = format!("{error:#}"), "could not read the level-up setting");
            return;
        }
    }
    let message = serenity::CreateMessage::new()
        .content(cheer(user, after, &new_roles))
        // Ping the member who levelled up, and nobody else: the role is named, not pinged.
        .allowed_mentions(serenity::CreateAllowedMentions::new().users([user]));
    if let Err(error) = channel.send_message(&ctx.http, message).await {
        tracing::debug!(%guild, %error, "could not announce a level-up");
    }
}

fn cheer(user: serenity::UserId, level: u64, new_roles: &[serenity::RoleId]) -> String {
    let mut text = format!("{} reached **level {level}**", user.mention());
    if !new_roles.is_empty() {
        let roles: Vec<String> = new_roles.iter().map(|role| role.mention().to_string()).collect();
        text.push_str(&format!(" and earned {}", roles.join(", ")));
    }
    text.push('!');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(ids: &[u64]) -> Vec<serenity::RoleId> {
        ids.iter().map(|id| serenity::RoleId::new(*id)).collect()
    }

    #[test]
    fn a_member_is_owed_every_role_up_to_their_level() {
        let level_roles = [(5, 500), (10, 1000), (20, 2000)];
        let owed = |level, has: &[u64]| -> Vec<u64> {
            missing(&level_roles, level, &roles(has)).into_iter().map(|(_, role)| role.get()).collect()
        };
        assert_eq!(owed(4, &[]), Vec::<u64>::new());
        assert_eq!(owed(5, &[]), vec![500]);
        // Someone who was already level 12 when the roles were set up gets both.
        assert_eq!(owed(12, &[]), vec![500, 1000]);
        assert_eq!(owed(12, &[500, 77]), vec![1000]);
        assert_eq!(owed(50, &[500, 1000, 2000]), Vec::<u64>::new());
    }

    #[test]
    fn a_failed_role_is_left_alone_for_a_while() {
        let giver = RoleGiver::default();
        let (guild, role) = (serenity::GuildId::new(1), serenity::RoleId::new(2));
        assert!(!giver.failed_lately(guild, role));
        giver.failed.lock().unwrap().insert((guild, role), Instant::now());
        assert!(giver.failed_lately(guild, role));
        assert!(!giver.failed_lately(guild, serenity::RoleId::new(3)));
        giver.forget_failure(guild, role);
        assert!(!giver.failed_lately(guild, role));
    }

    #[test]
    fn the_cheer_names_the_level_and_the_roles() {
        let user = serenity::UserId::new(42);
        assert_eq!(cheer(user, 3, &[]), "<@42> reached **level 3**!");
        assert_eq!(cheer(user, 5, &roles(&[500, 600])), "<@42> reached **level 5** and earned <@&500>, <@&600>!");
    }
}
