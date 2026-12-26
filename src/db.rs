//! SQLite storage: XP, level roles, quiz scores, per-server settings, how busy each channel is,
//! and which news post went to which server.
//!
//! Every call is one short local query, so the connection sits behind a plain mutex and is used
//! straight from async code.

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};

use anyhow::{Context as _, Result};
use rusqlite::{Connection, OptionalExtension, params};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS xp (
    guild_id        INTEGER NOT NULL,
    user_id         INTEGER NOT NULL,
    xp              INTEGER NOT NULL DEFAULT 0,
    messages        INTEGER NOT NULL DEFAULT 0,
    last_earned_at  INTEGER NOT NULL DEFAULT 0,   -- unix seconds
    PRIMARY KEY (guild_id, user_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS xp_board ON xp (guild_id, xp DESC);

CREATE TABLE IF NOT EXISTS guild_settings (
    guild_id         INTEGER PRIMARY KEY,
    news_channel_id  INTEGER,                      -- NULL = news off
    news_since       INTEGER NOT NULL DEFAULT 0,   -- unix seconds: only posts made after this are sent
    volume           INTEGER NOT NULL DEFAULT 100, -- percent
    levelup_messages INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS news_delivered (
    post_id      TEXT    NOT NULL,
    guild_id     INTEGER NOT NULL,
    delivered_at INTEGER NOT NULL,                 -- unix seconds
    PRIMARY KEY (post_id, guild_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS level_roles (
    guild_id INTEGER NOT NULL,
    level    INTEGER NOT NULL,                     -- reaching this level earns the role
    role_id  INTEGER NOT NULL,
    PRIMARY KEY (guild_id, level)
) WITHOUT ROWID;

-- Messages people wrote, counted per channel and hour. Only counts: no text, no names.
CREATE TABLE IF NOT EXISTS chat_activity (
    guild_id   INTEGER NOT NULL,
    channel_id INTEGER NOT NULL,
    hour       INTEGER NOT NULL,                   -- unix seconds / 3600
    messages   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (guild_id, channel_id, hour)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS quiz_scores (
    guild_id INTEGER NOT NULL,
    user_id  INTEGER NOT NULL,
    correct  INTEGER NOT NULL DEFAULT 0,
    played   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (guild_id, user_id)
) WITHOUT ROWID;
";

/// Columns added to `guild_settings` after the first release. A database made by an older
/// version gets them when it is opened.
const ADDED_SETTINGS: &[(&str, &str)] = &[
    ("welcome_channel_id", "INTEGER"), // NULL = no welcome cards
    ("namaz_reminders", "INTEGER NOT NULL DEFAULT 1"),
    ("namaz_voice", "INTEGER NOT NULL DEFAULT 1"),
    ("namaz_city", "TEXT NOT NULL DEFAULT 'dhaka'"),
    ("namaz_last", "INTEGER NOT NULL DEFAULT 0"), // unix seconds of the last prayer announced
];

/// How fast a message stops counting towards "where people are talking": after this many hours
/// it weighs half.
const ACTIVITY_HALF_LIFE_HOURS: f64 = 3.0;
/// Hours of channel activity that are kept.
const ACTIVITY_KEPT_HOURS: i64 = 48;

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XpChange {
    pub before: u64,
    pub after: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemberXp {
    pub xp: u64,
    pub messages: u64,
    /// 1 = first on the server.
    pub rank: u64,
}

/// A server's prayer reminder settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamazSettings {
    /// Whether a reminder is written in a text channel.
    pub reminders: bool,
    /// Whether the reminder is also spoken in a voice channel.
    pub voice: bool,
    /// Key of the city the times are worked out for.
    pub city: String,
    /// Unix seconds of the last prayer that was announced, so none is announced twice.
    pub last: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuizScore {
    pub user_id: u64,
    pub correct: u64,
    pub played: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewsTarget {
    pub guild_id: u64,
    pub channel_id: u64,
    pub since: i64,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("cannot open database {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA).context("cannot create the database tables")?;
        let existing: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('guild_settings')")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for (column, kind) in ADDED_SETTINGS {
            if !existing.iter().any(|name| name == column) {
                conn.execute_batch(&format!("ALTER TABLE guild_settings ADD COLUMN {column} {kind};"))
                    .with_context(|| format!("cannot add the {column} setting to the database"))?;
            }
        }
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave SQLite half-written, so keep going.
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // ---- XP ---------------------------------------------------------------------------------

    /// Adds `amount` XP unless the member earned some less than `cooldown` seconds ago.
    /// Returns the totals before and after, or `None` when the cooldown held it back.
    pub fn award_xp(&self, guild: u64, user: u64, amount: u64, now: i64, cooldown: i64) -> Result<Option<XpChange>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row: Option<(i64, i64)> = tx
            .query_row(
                "SELECT xp, last_earned_at FROM xp WHERE guild_id = ?1 AND user_id = ?2",
                params![guild as i64, user as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (before, last) = row.unwrap_or((0, 0));
        if row.is_some() && now - last < cooldown {
            return Ok(None);
        }
        let after = before + amount as i64;
        tx.execute(
            "INSERT INTO xp (guild_id, user_id, xp, messages, last_earned_at) VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT (guild_id, user_id)
             DO UPDATE SET xp = ?3, messages = messages + 1, last_earned_at = ?4",
            params![guild as i64, user as i64, after, now],
        )?;
        tx.commit()?;
        Ok(Some(XpChange { before: before as u64, after: after as u64 }))
    }

    /// Adds XP won outside chatting (a quiz). No cooldown, and it does not count as a message.
    pub fn add_xp(&self, guild: u64, user: u64, amount: u64) -> Result<XpChange> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let before: i64 = tx
            .query_row("SELECT xp FROM xp WHERE guild_id = ?1 AND user_id = ?2", params![guild as i64, user as i64], |r| {
                r.get(0)
            })
            .optional()?
            .unwrap_or(0);
        let after = before + amount as i64;
        tx.execute(
            "INSERT INTO xp (guild_id, user_id, xp) VALUES (?1, ?2, ?3)
             ON CONFLICT (guild_id, user_id) DO UPDATE SET xp = ?3",
            params![guild as i64, user as i64, after],
        )?;
        tx.commit()?;
        Ok(XpChange { before: before as u64, after: after as u64 })
    }

    pub fn member_xp(&self, guild: u64, user: u64) -> Result<Option<MemberXp>> {
        let conn = self.conn();
        let row: Option<(i64, i64)> = conn
            .query_row(
                "SELECT xp, messages FROM xp WHERE guild_id = ?1 AND user_id = ?2",
                params![guild as i64, user as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((xp, messages)) = row else { return Ok(None) };
        let ahead: i64 = conn.query_row(
            "SELECT COUNT(*) FROM xp WHERE guild_id = ?1 AND xp > ?2",
            params![guild as i64, xp],
            |r| r.get(0),
        )?;
        Ok(Some(MemberXp { xp: xp as u64, messages: messages as u64, rank: ahead as u64 + 1 }))
    }

    /// Top members of a server as `(user_id, xp)`, best first.
    pub fn leaderboard(&self, guild: u64, limit: u32) -> Result<Vec<(u64, u64)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT user_id, xp FROM xp WHERE guild_id = ?1 ORDER BY xp DESC, user_id ASC LIMIT ?2")?;
        let rows = stmt.query_map(params![guild as i64, limit], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- Level roles ------------------------------------------------------------------------

    /// The roles of a server as `(level, role_id)`, lowest level first.
    pub fn level_roles(&self, guild: u64) -> Result<Vec<(u64, u64)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT level, role_id FROM level_roles WHERE guild_id = ?1 ORDER BY level")?;
        let rows =
            stmt.query_map(params![guild as i64], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One role for each level: setting a level again replaces its role.
    pub fn set_level_role(&self, guild: u64, level: u64, role: u64) -> Result<()> {
        self.conn().execute(
            "INSERT INTO level_roles (guild_id, level, role_id) VALUES (?1, ?2, ?3)
             ON CONFLICT (guild_id, level) DO UPDATE SET role_id = ?3",
            params![guild as i64, level as i64, role as i64],
        )?;
        Ok(())
    }

    /// Returns whether that level had a role.
    pub fn remove_level_role(&self, guild: u64, level: u64) -> Result<bool> {
        let removed = self
            .conn()
            .execute("DELETE FROM level_roles WHERE guild_id = ?1 AND level = ?2", params![guild as i64, level as i64])?;
        Ok(removed > 0)
    }

    // ---- Quiz -------------------------------------------------------------------------------

    pub fn record_quiz_answer(&self, guild: u64, user: u64, correct: bool) -> Result<()> {
        self.conn().execute(
            "INSERT INTO quiz_scores (guild_id, user_id, correct, played) VALUES (?1, ?2, ?3, 1)
             ON CONFLICT (guild_id, user_id) DO UPDATE SET correct = correct + ?3, played = played + 1",
            params![guild as i64, user as i64, correct as i64],
        )?;
        Ok(())
    }

    /// The members with the most right answers, best first.
    pub fn quiz_top(&self, guild: u64, limit: u32) -> Result<Vec<QuizScore>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT user_id, correct, played FROM quiz_scores WHERE guild_id = ?1 AND correct > 0
             ORDER BY correct DESC, played ASC, user_id ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![guild as i64, limit], |r| {
            Ok(QuizScore {
                user_id: r.get::<_, i64>(0)? as u64,
                correct: r.get::<_, i64>(1)? as u64,
                played: r.get::<_, i64>(2)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- Where people are talking -----------------------------------------------------------

    /// Counts one message a person wrote in a channel.
    pub fn note_message(&self, guild: u64, channel: u64, now: i64) -> Result<()> {
        self.conn().execute(
            "INSERT INTO chat_activity (guild_id, channel_id, hour, messages) VALUES (?1, ?2, ?3, 1)
             ON CONFLICT (guild_id, channel_id, hour) DO UPDATE SET messages = messages + 1",
            params![guild as i64, channel as i64, now.div_euclid(3600)],
        )?;
        Ok(())
    }

    /// The channels of a server where people talked lately, busiest first. A message counts for
    /// less the older it is, so a channel that is lively now beats one that was lively yesterday.
    pub fn busiest_channels(&self, guild: u64, now: i64) -> Result<Vec<u64>> {
        let this_hour = now.div_euclid(3600);
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT channel_id, hour, messages FROM chat_activity WHERE guild_id = ?1 AND hour > ?2",
        )?;
        let rows = stmt.query_map(params![guild as i64, this_hour - ACTIVITY_KEPT_HOURS], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        })?;
        let mut scores: Vec<(u64, f64)> = Vec::new();
        for row in rows {
            let (channel, hour, messages) = row?;
            let age = (this_hour - hour).max(0) as f64;
            let weight = messages as f64 * 0.5f64.powf(age / ACTIVITY_HALF_LIFE_HOURS);
            match scores.iter_mut().find(|(id, _)| *id == channel) {
                Some((_, score)) => *score += weight,
                None => scores.push((channel, weight)),
            }
        }
        scores.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        Ok(scores.into_iter().map(|(channel, _)| channel).collect())
    }

    /// Forgets activity too old to matter.
    pub fn prune_chat_activity(&self, now: i64) -> Result<usize> {
        Ok(self
            .conn()
            .execute("DELETE FROM chat_activity WHERE hour <= ?1", params![now.div_euclid(3600) - ACTIVITY_KEPT_HOURS])?)
    }

    // ---- Settings ---------------------------------------------------------------------------

    /// Writes one setting of a server and leaves its others as they are.
    fn set_setting(&self, guild: u64, column: &'static str, value: impl rusqlite::ToSql) -> Result<()> {
        self.conn().execute(
            &format!(
                "INSERT INTO guild_settings (guild_id, {column}) VALUES (?1, ?2)
                 ON CONFLICT (guild_id) DO UPDATE SET {column} = ?2"
            ),
            params![guild as i64, value],
        )?;
        Ok(())
    }

    /// The channel that gets a card for every new member, if the server chose one.
    pub fn welcome_channel(&self, guild: u64) -> Result<Option<u64>> {
        let channel: Option<Option<i64>> = self
            .conn()
            .query_row("SELECT welcome_channel_id FROM guild_settings WHERE guild_id = ?1", params![guild as i64], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(channel.flatten().map(|id| id as u64))
    }

    pub fn set_welcome_channel(&self, guild: u64, channel: Option<u64>) -> Result<()> {
        self.set_setting(guild, "welcome_channel_id", channel.map(|id| id as i64))
    }

    pub fn namaz_settings(&self, guild: u64) -> Result<NamazSettings> {
        let row = self
            .conn()
            .query_row(
                "SELECT namaz_reminders, namaz_voice, namaz_city, namaz_last FROM guild_settings WHERE guild_id = ?1",
                params![guild as i64],
                |r| Ok(NamazSettings { reminders: r.get(0)?, voice: r.get(1)?, city: r.get(2)?, last: r.get(3)? }),
            )
            .optional()?;
        Ok(row.unwrap_or_else(|| NamazSettings { reminders: true, voice: true, city: "dhaka".to_owned(), last: 0 }))
    }

    pub fn set_namaz_reminders(&self, guild: u64, on: bool) -> Result<()> {
        self.set_setting(guild, "namaz_reminders", on)
    }

    pub fn set_namaz_voice(&self, guild: u64, on: bool) -> Result<()> {
        self.set_setting(guild, "namaz_voice", on)
    }

    pub fn set_namaz_city(&self, guild: u64, city: &str) -> Result<()> {
        self.set_setting(guild, "namaz_city", city)
    }

    pub fn set_namaz_last(&self, guild: u64, at: i64) -> Result<()> {
        self.set_setting(guild, "namaz_last", at)
    }

    pub fn volume(&self, guild: u64) -> Result<u16> {
        let percent: Option<i64> = self
            .conn()
            .query_row("SELECT volume FROM guild_settings WHERE guild_id = ?1", params![guild as i64], |r| r.get(0))
            .optional()?;
        Ok(percent.unwrap_or(100).clamp(0, 200) as u16)
    }

    pub fn set_volume(&self, guild: u64, percent: u16) -> Result<()> {
        self.conn().execute(
            "INSERT INTO guild_settings (guild_id, volume) VALUES (?1, ?2)
             ON CONFLICT (guild_id) DO UPDATE SET volume = ?2",
            params![guild as i64, percent],
        )?;
        Ok(())
    }

    pub fn levelup_messages(&self, guild: u64) -> Result<bool> {
        let on: Option<bool> = self
            .conn()
            .query_row("SELECT levelup_messages FROM guild_settings WHERE guild_id = ?1", params![guild as i64], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(on.unwrap_or(true))
    }

    pub fn set_levelup_messages(&self, guild: u64, on: bool) -> Result<()> {
        self.conn().execute(
            "INSERT INTO guild_settings (guild_id, levelup_messages) VALUES (?1, ?2)
             ON CONFLICT (guild_id) DO UPDATE SET levelup_messages = ?2",
            params![guild as i64, on],
        )?;
        Ok(())
    }

    // ---- News -------------------------------------------------------------------------------

    /// Sends news to `channel` from `since` on, or turns news off with `None`.
    pub fn set_news_channel(&self, guild: u64, channel: Option<u64>, since: i64) -> Result<()> {
        self.conn().execute(
            "INSERT INTO guild_settings (guild_id, news_channel_id, news_since) VALUES (?1, ?2, ?3)
             ON CONFLICT (guild_id) DO UPDATE SET news_channel_id = ?2, news_since = ?3",
            params![guild as i64, channel.map(|c| c as i64), since],
        )?;
        Ok(())
    }

    pub fn news_target(&self, guild: u64) -> Result<Option<NewsTarget>> {
        Ok(self.news_targets()?.into_iter().find(|t| t.guild_id == guild))
    }

    pub fn news_targets(&self) -> Result<Vec<NewsTarget>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT guild_id, news_channel_id, news_since FROM guild_settings WHERE news_channel_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(NewsTarget {
                guild_id: r.get::<_, i64>(0)? as u64,
                channel_id: r.get::<_, i64>(1)? as u64,
                since: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn news_delivered(&self, post_id: &str, guild: u64) -> Result<bool> {
        let found: Option<i64> = self
            .conn()
            .query_row(
                "SELECT 1 FROM news_delivered WHERE post_id = ?1 AND guild_id = ?2",
                params![post_id, guild as i64],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn mark_news_delivered(&self, post_id: &str, guild: u64, now: i64) -> Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO news_delivered (post_id, guild_id, delivered_at) VALUES (?1, ?2, ?3)",
            params![post_id, guild as i64, now],
        )?;
        Ok(())
    }

    /// Forgets deliveries older than `before`: those posts are too old to be sent again anyway.
    pub fn prune_news_delivered(&self, before: i64) -> Result<usize> {
        Ok(self.conn().execute("DELETE FROM news_delivered WHERE delivered_at < ?1", params![before])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xp_adds_up_and_the_cooldown_holds() {
        let db = Db::in_memory().unwrap();
        assert_eq!(db.award_xp(1, 7, 20, 1_000, 60).unwrap(), Some(XpChange { before: 0, after: 20 }));
        // 30 seconds later: too soon.
        assert_eq!(db.award_xp(1, 7, 20, 1_030, 60).unwrap(), None);
        // A full minute later it counts again.
        assert_eq!(db.award_xp(1, 7, 15, 1_060, 60).unwrap(), Some(XpChange { before: 20, after: 35 }));
        let me = db.member_xp(1, 7).unwrap().unwrap();
        assert_eq!((me.xp, me.messages, me.rank), (35, 2, 1));
    }

    #[test]
    fn xp_is_kept_apart_per_server() {
        let db = Db::in_memory().unwrap();
        db.award_xp(1, 7, 20, 1_000, 60).unwrap();
        db.award_xp(2, 7, 25, 1_000, 60).unwrap();
        assert_eq!(db.member_xp(1, 7).unwrap().unwrap().xp, 20);
        assert_eq!(db.member_xp(2, 7).unwrap().unwrap().xp, 25);
        assert_eq!(db.member_xp(3, 7).unwrap(), None);
    }

    #[test]
    fn leaderboard_is_best_first_and_rank_matches_it() {
        let db = Db::in_memory().unwrap();
        db.award_xp(1, 10, 15, 1_000, 60).unwrap();
        db.award_xp(1, 11, 25, 1_000, 60).unwrap();
        db.award_xp(1, 12, 20, 1_000, 60).unwrap();
        assert_eq!(db.leaderboard(1, 10).unwrap(), vec![(11, 25), (12, 20), (10, 15)]);
        assert_eq!(db.leaderboard(1, 2).unwrap().len(), 2);
        assert_eq!(db.member_xp(1, 12).unwrap().unwrap().rank, 2);
    }

    #[test]
    fn settings_have_defaults_and_do_not_overwrite_each_other() {
        let db = Db::in_memory().unwrap();
        assert_eq!(db.volume(1).unwrap(), 100);
        assert!(db.levelup_messages(1).unwrap());

        db.set_news_channel(1, Some(55), 1_000).unwrap();
        db.set_volume(1, 40).unwrap();
        db.set_levelup_messages(1, false).unwrap();

        assert_eq!(db.volume(1).unwrap(), 40);
        assert!(!db.levelup_messages(1).unwrap());
        assert_eq!(db.news_target(1).unwrap(), Some(NewsTarget { guild_id: 1, channel_id: 55, since: 1_000 }));
    }

    #[test]
    fn quiz_xp_adds_up_without_a_cooldown_or_a_message() {
        let db = Db::in_memory().unwrap();
        assert_eq!(db.add_xp(1, 7, 20).unwrap(), XpChange { before: 0, after: 20 });
        assert_eq!(db.add_xp(1, 7, 20).unwrap(), XpChange { before: 20, after: 40 });
        let me = db.member_xp(1, 7).unwrap().unwrap();
        assert_eq!((me.xp, me.messages), (40, 0));
        // A message right after still counts: quiz XP does not start the chat cooldown.
        assert_eq!(db.award_xp(1, 7, 15, 1_000, 60).unwrap(), Some(XpChange { before: 40, after: 55 }));
    }

    #[test]
    fn level_roles_are_one_per_level_and_sorted() {
        let db = Db::in_memory().unwrap();
        db.set_level_role(1, 10, 500).unwrap();
        db.set_level_role(1, 5, 400).unwrap();
        db.set_level_role(1, 10, 600).unwrap(); // replaces the role of level 10
        db.set_level_role(2, 5, 999).unwrap();
        assert_eq!(db.level_roles(1).unwrap(), vec![(5, 400), (10, 600)]);
        assert!(db.remove_level_role(1, 5).unwrap());
        assert!(!db.remove_level_role(1, 5).unwrap());
        assert_eq!(db.level_roles(1).unwrap(), vec![(10, 600)]);
    }

    #[test]
    fn quiz_scores_rank_by_right_answers() {
        let db = Db::in_memory().unwrap();
        for (user, correct) in [(7, true), (7, true), (7, false), (8, true), (9, false)] {
            db.record_quiz_answer(1, user, correct).unwrap();
        }
        let top = db.quiz_top(1, 10).unwrap();
        assert_eq!(top, vec![
            QuizScore { user_id: 7, correct: 2, played: 3 },
            QuizScore { user_id: 8, correct: 1, played: 1 },
        ]);
        assert!(db.quiz_top(2, 10).unwrap().is_empty());
    }

    #[test]
    fn the_busiest_channel_is_the_one_people_talk_in_now() {
        let db = Db::in_memory().unwrap();
        let now = 1_000 * 3600;
        // Yesterday #10 was very busy; in the last hour people moved to #20.
        for _ in 0..200 {
            db.note_message(1, 10, now - 24 * 3600).unwrap();
        }
        for _ in 0..12 {
            db.note_message(1, 20, now - 600).unwrap();
        }
        db.note_message(1, 30, now - 2 * 3600).unwrap();
        db.note_message(2, 99, now).unwrap();
        assert_eq!(db.busiest_channels(1, now).unwrap(), vec![20, 10, 30]);
        // Nothing older than two days is used, or kept.
        db.note_message(1, 40, now - 49 * 3600).unwrap();
        assert!(!db.busiest_channels(1, now).unwrap().contains(&40));
        assert_eq!(db.prune_chat_activity(now).unwrap(), 1);
        assert!(db.busiest_channels(3, now).unwrap().is_empty());
    }

    #[test]
    fn new_settings_have_defaults_and_keep_the_old_ones() {
        let db = Db::in_memory().unwrap();
        let fresh = db.namaz_settings(1).unwrap();
        assert_eq!(fresh, NamazSettings { reminders: true, voice: true, city: "dhaka".to_owned(), last: 0 });
        assert_eq!(db.welcome_channel(1).unwrap(), None);

        db.set_volume(1, 40).unwrap();
        db.set_namaz_voice(1, false).unwrap();
        db.set_namaz_city(1, "sylhet").unwrap();
        db.set_namaz_last(1, 12_345).unwrap();
        db.set_welcome_channel(1, Some(77)).unwrap();

        let saved = db.namaz_settings(1).unwrap();
        assert_eq!(saved, NamazSettings { reminders: true, voice: false, city: "sylhet".to_owned(), last: 12_345 });
        assert_eq!(db.welcome_channel(1).unwrap(), Some(77));
        assert_eq!(db.volume(1).unwrap(), 40);
        db.set_welcome_channel(1, None).unwrap();
        assert_eq!(db.welcome_channel(1).unwrap(), None);
    }

    #[test]
    fn a_database_from_the_first_release_gets_the_new_settings() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE guild_settings (
                guild_id INTEGER PRIMARY KEY, news_channel_id INTEGER, news_since INTEGER NOT NULL DEFAULT 0,
                volume INTEGER NOT NULL DEFAULT 100, levelup_messages INTEGER NOT NULL DEFAULT 1);
             INSERT INTO guild_settings (guild_id, volume) VALUES (1, 55);",
        )
        .unwrap();
        let db = Db::init(conn).unwrap();
        assert_eq!(db.volume(1).unwrap(), 55);
        assert!(db.namaz_settings(1).unwrap().reminders);
        db.set_namaz_reminders(1, false).unwrap();
        assert!(!db.namaz_settings(1).unwrap().reminders);
        // Opening it a second time changes nothing.
        let again = Db::init(std::mem::replace(&mut *db.conn(), Connection::open_in_memory().unwrap())).unwrap();
        assert!(!again.namaz_settings(1).unwrap().reminders);
    }

    #[test]
    fn news_can_be_turned_off_and_deliveries_are_remembered_per_server() {
        let db = Db::in_memory().unwrap();
        db.set_news_channel(1, Some(55), 1_000).unwrap();
        db.set_news_channel(2, Some(66), 2_000).unwrap();
        assert_eq!(db.news_targets().unwrap().len(), 2);

        db.mark_news_delivered("post-a", 1, 3_000).unwrap();
        db.mark_news_delivered("post-a", 1, 3_001).unwrap(); // twice is harmless
        assert!(db.news_delivered("post-a", 1).unwrap());
        assert!(!db.news_delivered("post-a", 2).unwrap());

        db.set_news_channel(1, None, 0).unwrap();
        assert_eq!(db.news_target(1).unwrap(), None);
        assert_eq!(db.news_targets().unwrap().len(), 1);

        assert_eq!(db.prune_news_delivered(3_000).unwrap(), 0);
        assert_eq!(db.prune_news_delivered(3_001).unwrap(), 1);
        assert!(!db.news_delivered("post-a", 1).unwrap());
    }
}
