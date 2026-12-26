//! The news quiz: questions made from the day's Zwifty stories.
//!
//! A question is a sentence of a story with one fact taken out, and four choices for it. Two
//! kinds of fact are used, because they can be found without understanding the text: numbers,
//! and the places a story is tagged with. The wrong choices are numbers of the same size, or
//! places from the other stories.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use poise::serenity_prelude as serenity;
use rand::{
    Rng, RngExt as _,
    seq::{IndexedRandom as _, SliceRandom as _},
};

use crate::{
    config::NewsConfig,
    news::{self, Post},
};

/// Choices under each question.
pub const CHOICES: usize = 4;
/// Buttons carry `quiz:<number of the choice>`.
pub const BUTTON_PREFIX: &str = "quiz:";
/// How much of the sentence is shown on each side of the gap, in characters.
const SIDE_LIMIT: usize = 170;
/// How long the page's posts are reused before they are read again.
const POSTS_FRESH: Duration = Duration::from_secs(300);
/// Questions a server does not get again while they are among its last this-many.
const REMEMBERED: usize = 60;

const MONTHS: [&str; 23] = [
    "january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november",
    "december", "jan", "feb", "mar", "apr", "jun", "jul", "aug", "sep", "sept", "oct", "nov",
];
/// After a number, these words mean it is not a count of something ("725 is cancelled",
/// "from 9 am", "26 to 31 December").
const NOT_A_UNIT: [&str; 25] = [
    "is", "are", "was", "were", "and", "or", "to", "from", "on", "in", "at", "of", "for", "the", "a", "an", "with",
    "by", "until", "will", "has", "had", "as", "am", "pm",
];
/// Before a tagged name, these words mean it is a place.
const PLACE_WORDS: [&str; 4] = ["in", "at", "near", "from"];
/// Tagged on almost every story, so it would give the answer away.
const TOO_COMMON: &str = "Bangladesh";

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    /// Names the fact that was taken out, so the same question is not asked again soon.
    pub key: String,
    /// The sentence up to the gap, and after it.
    pub before: String,
    pub after: String,
    pub choices: Vec<String>,
    /// Which of `choices` is right.
    pub answer: usize,
    /// The story on Facebook.
    pub link: Option<String>,
}

// ---- Reading a story ----------------------------------------------------------------------------

struct Story {
    /// The opening paragraph, cut into sentences.
    sentences: Vec<String>,
    /// The bullet points under it.
    points: Vec<String>,
    /// Hashtags, as words: `#MahiyaMahi` is "Mahiya Mahi".
    tags: Vec<String>,
}

fn read(message: &str) -> Story {
    // The hashtags and the credit line come last and are not part of the story.
    let body: Vec<&str> = message.lines().map(str::trim).take_while(|line| !line.starts_with('#')).collect();
    let lead: Vec<&str> = body.iter().copied().take_while(|line| !line.is_empty()).collect();
    let points = body
        .iter()
        .filter_map(|line| line.strip_prefix('•'))
        .map(|point| point.trim().to_owned())
        .filter(|point| !point.is_empty())
        .collect();
    let tags = message
        .split_whitespace()
        .filter_map(|word| word.strip_prefix('#'))
        .map(|tag| tag.chars().take_while(|c| c.is_alphanumeric()).collect::<String>())
        .filter(|tag| !tag.is_empty())
        .map(|tag| words_of_tag(&tag))
        .collect();
    Story { sentences: sentences(&lead.join(" ")), points, tags }
}

/// `AirQuality` → `Air Quality`. `BGB` and `Dhaka` stay as they are.
fn words_of_tag(tag: &str) -> String {
    let mut words = String::with_capacity(tag.len() + 2);
    let mut previous = None::<char>;
    for character in tag.chars() {
        if character.is_uppercase() && previous.is_some_and(char::is_lowercase) {
            words.push(' ');
        }
        words.push(character);
        previous = Some(character);
    }
    words
}

/// Cuts a paragraph into sentences: at a full stop, question mark or exclamation mark followed
/// by a space and a capital letter. A short capitalised word before the stop ("Md.", "Dr.") is
/// taken for an abbreviation and does not end a sentence.
fn sentences(paragraph: &str) -> Vec<String> {
    let characters: Vec<(usize, char)> = paragraph.char_indices().collect();
    let mut sentences = Vec::new();
    let mut start = 0;
    for (index, (at, character)) in characters.iter().enumerate() {
        if !matches!(character, '.' | '?' | '!') {
            continue;
        }
        let ends_here = characters.get(index + 1).is_some_and(|(_, c)| *c == ' ')
            && characters.get(index + 2).is_some_and(|(_, c)| c.is_uppercase() || *c == '"' || *c == '“');
        let last_word = paragraph[start..*at].rsplit(' ').next().unwrap_or_default();
        let abbreviation = *character == '.'
            && last_word.chars().count() <= 3
            && last_word.chars().next().is_some_and(char::is_uppercase)
            && last_word.chars().all(char::is_alphabetic);
        if ends_here && !abbreviation {
            sentences.push(paragraph[start..=*at].trim().to_owned());
            start = at + 1;
        }
    }
    let rest = paragraph[start..].trim();
    if !rest.is_empty() {
        sentences.push(rest.to_owned());
    }
    sentences
}

// ---- Numbers ------------------------------------------------------------------------------------

/// A number as it is written in a story: `260,000`, `1.1`, `34.5%`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Number {
    value: f64,
    /// Digits after the decimal point.
    decimals: usize,
    /// Written with commas between the thousands.
    grouped: bool,
    percent: bool,
}

impl Number {
    fn parse(token: &str) -> Option<Self> {
        let (digits, percent) = match token.strip_suffix('%') {
            Some(digits) => (digits, true),
            None => (token, false),
        };
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let grouped = whole.contains(',');
        if grouped {
            // Only 12,345,678. A lakh-style 1,05,900 would come back out looking different.
            let mut groups = whole.split(',');
            let first = groups.next().unwrap_or_default();
            if first.is_empty() || first.len() > 3 || groups.any(|group| group.len() != 3) {
                return None;
            }
        }
        let value: f64 = format!("{}.{}", whole.replace(',', ""), if fraction.is_empty() { "0" } else { fraction }).parse().ok()?;
        Some(Self { value, decimals: fraction.len(), grouped, percent })
    }

    /// Another value, written the way this number is.
    fn write(&self, value: f64) -> String {
        let fixed = format!("{value:.*}", self.decimals);
        let (whole, fraction) = fixed.split_once('.').unwrap_or((&fixed, ""));
        // A number under a thousand shows no grouping either way, so a larger wrong answer for
        // it is grouped: 564 is offered next to 1,410, not next to 1410.
        let whole = if self.grouped || self.value < 1000.0 {
            crate::cards::grouped(whole.parse().unwrap_or(0))
        } else {
            whole.to_owned()
        };
        let mut written = whole;
        if !fraction.is_empty() {
            written.push('.');
            written.push_str(fraction);
        }
        if self.percent {
            written.push('%');
        }
        written
    }

    /// Three wrong answers of about the same size, written the same way.
    fn wrong_answers(&self, rng: &mut impl Rng) -> Option<Vec<String>> {
        let value = self.value;
        let mut others: Vec<f64> = Vec::new();
        if self.percent {
            // Shares a few points off; a share of something stays between 0 and 100.
            for points in 3..=25 {
                others.extend([value - f64::from(points), value + f64::from(points)]);
            }
            others.retain(|other| *other > 0.0 && (value > 100.0 || *other < 100.0));
        } else if self.decimals > 0 {
            others.extend([0.5, 0.6, 0.7, 0.8, 1.2, 1.3, 1.5, 1.8, 2.0].map(|factor| value * factor));
        } else if value < 100.0 {
            let reach = if value < 20.0 { 9 } else { 30 };
            let nearest = if value < 20.0 { 1 } else { 2 };
            for step in nearest..=reach {
                others.extend([value - f64::from(step), value + f64::from(step)]);
            }
            others.retain(|other| *other >= 1.0);
        } else {
            // As round as the real one: 260,000 is offered next to 130,000, not next to 131,417.
            let digits = format!("{value:.0}");
            let significant = digits.trim_end_matches('0').len().max(1) as i32;
            let unit = 10f64.powi(digits.len() as i32 - significant);
            others.extend(
                [0.4, 0.5, 0.6, 0.75, 0.8, 1.2, 1.25, 1.5, 2.0, 2.5, 3.0].map(|factor| (value * factor / unit).round() * unit),
            );
            others.retain(|other| *other >= 1.0);
        }

        let right = self.write(value);
        let mut written: Vec<String> = Vec::new();
        for other in others {
            let other = self.write(other);
            if other != right && !written.contains(&other) {
                written.push(other);
            }
        }
        written.shuffle(rng);
        written.truncate(CHOICES - 1);
        (written.len() == CHOICES - 1).then_some(written)
    }
}

fn bare_word(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()
}

/// Where in `text` a number stands that counts or measures something, as byte ranges. Dates,
/// years, times of day, ranges and numbers that are part of a name are left out.
fn number_gaps(text: &str) -> Vec<(usize, usize)> {
    let characters: Vec<(usize, char)> = text.char_indices().collect();
    let character = |index: usize| characters.get(index).map_or(' ', |(_, c)| *c);
    let mut gaps = Vec::new();
    let mut index = 0;
    while index < characters.len() {
        if !character(index).is_ascii_digit() {
            index += 1;
            continue;
        }
        let first = index;
        index += 1;
        loop {
            if character(index).is_ascii_digit() {
                index += 1;
            } else if matches!(character(index), ',' | '.') && character(index + 1).is_ascii_digit() {
                index += 2;
            } else {
                break;
            }
        }
        let percent = character(index) == '%';
        if percent {
            index += 1;
        }
        let start = characters[first].0;
        let end = characters.get(index).map_or(text.len(), |(at, _)| *at);
        let token = &text[start..end];
        let before = if first == 0 { ' ' } else { character(first - 1) };
        let (after, then) = (character(index), character(index + 1));

        // Part of a word or a name: "A(H1N1)", "No.3", "Grade-9", "51st", "10:30", "764/763".
        if before.is_alphanumeric() || ":/-(.#".contains(before) || after.is_alphabetic() || matches!(after, ':' | '/') {
            continue;
        }
        // The first half of a range: "1-2 degrees".
        if after == '-' && then.is_ascii_digit() {
            continue;
        }
        let previous = text[..start].split_whitespace().next_back().map(bare_word).unwrap_or_default();
        let next = text[end..].trim_start_matches('-').split_whitespace().next().unwrap_or_default();
        let next_bare = bare_word(next);
        if MONTHS.contains(&previous.as_str()) || MONTHS.contains(&next_bare.as_str()) {
            continue;
        }
        let digits_only = token.chars().all(|c| c.is_ascii_digit());
        if digits_only && token.len() == 4 && (1900..=2100).contains(&token.parse::<u32>().unwrap_or(0)) {
            continue;
        }
        if percent {
            // One end of a range of shares: "90% to 95%".
            if next_bare == "to" || previous == "to" {
                continue;
            }
        } else {
            // It has to count something: a small word follows ("21 leaders", "48-hour").
            let counts_something = (after == ' ' || after == '-')
                && next.chars().next().is_some_and(char::is_lowercase)
                && !NOT_A_UNIT.contains(&next_bare.as_str());
            if !counts_something {
                continue;
            }
        }
        gaps.push((start, end));
    }
    gaps
}

// ---- Places -------------------------------------------------------------------------------------

/// Where `place` stands in `text` as a place: after "in", "at", "near" or "from".
fn place_gap(text: &str, place: &str) -> Option<(usize, usize)> {
    text.match_indices(place).map(|(start, found)| (start, start + found.len())).find(|(start, end)| {
        let whole_word = !text[*end..].chars().next().is_some_and(char::is_alphanumeric);
        let previous = text[..*start].split_whitespace().next_back().unwrap_or_default();
        whole_word && text[..*start].ends_with(' ') && PLACE_WORDS.contains(&previous)
    })
}

/// Every place the stories are tagged with: the pool the wrong answers come from.
fn places<'a>(stories: impl IntoIterator<Item = &'a Story>) -> Vec<String> {
    let mut places: Vec<String> = Vec::new();
    for story in stories {
        for tag in &story.tags {
            let is_place = story.sentences.iter().any(|sentence| place_gap(sentence, tag).is_some());
            if is_place && tag != TOO_COMMON && !places.contains(tag) {
                places.push(tag.clone());
            }
        }
    }
    places
}

// ---- Making a question --------------------------------------------------------------------------

enum Fact {
    Number(Number),
    Place,
}

/// One fact that could be asked for.
struct Candidate {
    key: String,
    sentence: String,
    gap: (usize, usize),
    fact: Fact,
    /// Facts in the opening sentence are asked three times as often as those in the bullets.
    weight: u32,
}

fn candidates(post: &Post, story: &Story, places: &[String]) -> Vec<Candidate> {
    let mut found = Vec::new();
    let parts = story.sentences.iter().map(|sentence| (sentence, 3)).chain(story.points.iter().map(|point| (point, 1)));
    for (sentence, weight) in parts {
        for gap in number_gaps(sentence) {
            let token = &sentence[gap.0..gap.1];
            if let Some(number) = Number::parse(token) {
                found.push(Candidate {
                    key: format!("{}#{token}#{}", post.id, gap.0),
                    sentence: sentence.clone(),
                    gap,
                    fact: Fact::Number(number),
                    weight,
                });
            }
        }
    }
    for sentence in &story.sentences {
        for place in story.tags.iter().filter(|tag| places.contains(tag)) {
            if let Some(gap) = place_gap(sentence, place) {
                found.push(Candidate {
                    key: format!("{}#{place}", post.id),
                    sentence: sentence.clone(),
                    gap,
                    fact: Fact::Place,
                    weight: 3,
                });
            }
        }
    }
    found
}

/// At most `SIDE_LIMIT` characters of the text next to the gap, cut at a space.
fn near_gap(text: &str, before_gap: bool) -> String {
    if text.chars().count() <= SIDE_LIMIT {
        return text.to_owned();
    }
    if before_gap {
        let kept: String = text.chars().rev().take(SIDE_LIMIT).collect::<Vec<_>>().into_iter().rev().collect();
        let kept = kept.split_once(' ').map_or(kept.as_str(), |(_, rest)| rest);
        format!("…{kept}")
    } else {
        let kept: String = text.chars().take(SIDE_LIMIT).collect();
        let kept = kept.rsplit_once(' ').map_or(kept.as_str(), |(rest, _)| rest);
        format!("{kept}…")
    }
}

impl Candidate {
    fn question(&self, post: &Post, places: &[String], rng: &mut impl Rng) -> Option<Question> {
        let right = self.sentence[self.gap.0..self.gap.1].to_owned();
        let mut choices = match &self.fact {
            Fact::Number(number) => number.wrong_answers(rng)?,
            Fact::Place => {
                // Places this story does not mention at all, or two answers could be right.
                let message = post.message.as_deref().unwrap_or_default();
                let elsewhere: Vec<&String> = places.iter().filter(|place| !message.contains(place.as_str())).collect();
                let picked: Vec<String> = elsewhere.sample(rng, CHOICES - 1).map(|place| (*place).clone()).collect();
                (picked.len() == CHOICES - 1).then_some(picked)?
            }
        };
        choices.push(right.clone());
        choices.shuffle(rng);
        Some(Question {
            key: self.key.clone(),
            before: near_gap(&self.sentence[..self.gap.0], true),
            after: near_gap(&self.sentence[self.gap.1..], false),
            answer: choices.iter().position(|choice| *choice == right)?,
            choices,
            link: post.permalink_url.clone().filter(|link| link.starts_with("https://")),
        })
    }
}

/// A question from one of the stories, or `None` when they hold no fact that can be asked for
/// and has not been asked (`asked` says which were). Each story is as likely as any other,
/// however many numbers it has.
pub fn make(posts: &[Post], asked: &dyn Fn(&str) -> bool, rng: &mut impl Rng) -> Option<Question> {
    let told: Vec<(&Post, Story)> =
        posts.iter().filter_map(|post| Some((post, read(post.message.as_deref()?)))).collect();
    let places = places(told.iter().map(|(_, story)| story));

    let mut open: Vec<(&Post, Vec<Candidate>)> = told
        .iter()
        .map(|(post, story)| {
            let mut found = candidates(post, story, &places);
            found.retain(|candidate| !asked(&candidate.key));
            (*post, found)
        })
        .filter(|(_, found)| !found.is_empty())
        .collect();

    while !open.is_empty() {
        let story = rng.random_range(0..open.len());
        let (post, found) = &mut open[story];
        let total: u32 = found.iter().map(|candidate| candidate.weight).sum();
        let mut ticket = rng.random_range(0..total);
        let chosen = found
            .iter()
            .position(|candidate| {
                if ticket < candidate.weight {
                    return true;
                }
                ticket -= candidate.weight;
                false
            })
            .unwrap_or(0);
        let candidate = found.swap_remove(chosen);
        if let Some(question) = candidate.question(post, &places, rng) {
            return Some(question);
        }
        if found.is_empty() {
            open.swap_remove(story);
        }
    }
    None
}

// ---- Open questions -----------------------------------------------------------------------------

/// What one member answered.
#[derive(Debug, Clone)]
pub struct Pick {
    pub user: serenity::UserId,
    /// The member's roles, for the level roles a right answer may earn.
    pub roles: Vec<serenity::RoleId>,
    pub choice: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answered {
    Recorded,
    /// One answer each: the first one stands.
    Already,
    /// Time is up, or the bot was restarted since the question was asked.
    Closed,
}

/// The questions that are open now, and what each server was asked lately.
#[derive(Default)]
pub struct Games {
    open: Mutex<HashMap<serenity::MessageId, Vec<Pick>>>,
    busy: Mutex<HashSet<serenity::ChannelId>>,
    asked: Mutex<HashMap<serenity::GuildId, VecDeque<String>>>,
    posts: tokio::sync::Mutex<Option<(Instant, Arc<Vec<Post>>)>>,
}

/// Holds a channel for one question. Dropping it frees the channel.
pub struct Turn<'a> {
    games: &'a Games,
    channel: serenity::ChannelId,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.games.busy.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.channel);
    }
}

impl Games {
    /// One question at a time in a channel. `None` when one is open there.
    pub fn take_turn(&self, channel: serenity::ChannelId) -> Option<Turn<'_>> {
        let free = self.busy.lock().unwrap_or_else(|p| p.into_inner()).insert(channel);
        // Made only when the channel was free: dropping a `Turn` frees its channel.
        free.then(|| Turn { games: self, channel })
    }

    /// The page's newest posts, read at most once in five minutes however often people play.
    pub async fn posts(&self, http: &reqwest::Client, config: &NewsConfig) -> Result<Arc<Vec<Post>>> {
        let mut kept = self.posts.lock().await;
        if let Some((read_at, posts)) = kept.as_ref()
            && read_at.elapsed() < POSTS_FRESH
        {
            return Ok(posts.clone());
        }
        let posts = Arc::new(news::fetch(http, config).await?);
        *kept = Some((Instant::now(), posts.clone()));
        Ok(posts)
    }

    pub fn was_asked(&self, guild: serenity::GuildId, key: &str) -> bool {
        self.asked.lock().unwrap_or_else(|p| p.into_inner()).get(&guild).is_some_and(|keys| keys.iter().any(|k| k == key))
    }

    pub fn remember(&self, guild: serenity::GuildId, key: &str) {
        let mut asked = self.asked.lock().unwrap_or_else(|p| p.into_inner());
        let keys = asked.entry(guild).or_default();
        keys.push_back(key.to_owned());
        while keys.len() > REMEMBERED {
            keys.pop_front();
        }
    }

    /// Starts taking answers for the question in `message`.
    pub fn open(&self, message: serenity::MessageId) {
        self.open.lock().unwrap_or_else(|p| p.into_inner()).insert(message, Vec::new());
    }

    pub fn answer(&self, message: serenity::MessageId, pick: Pick) -> Answered {
        let mut open = self.open.lock().unwrap_or_else(|p| p.into_inner());
        match open.get_mut(&message) {
            None => Answered::Closed,
            Some(picks) if picks.iter().any(|earlier| earlier.user == pick.user) => Answered::Already,
            Some(picks) => {
                picks.push(pick);
                Answered::Recorded
            }
        }
    }

    /// Stops taking answers and returns them in the order they came.
    pub fn close(&self, message: serenity::MessageId) -> Vec<Pick> {
        self.open.lock().unwrap_or_else(|p| p.into_inner()).remove(&message).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use rand::SeedableRng as _;

    use super::*;

    fn rng(seed: u64) -> rand::rngs::StdRng {
        rand::rngs::StdRng::seed_from_u64(seed)
    }

    /// Live: reads the real page and prints the questions its stories give. Needs FB_PAGE_ID and
    /// FB_PAGE_TOKEN in the environment.
    #[tokio::test]
    #[ignore = "uses the network and the page token"]
    async fn live_questions_from_the_page() {
        let config = NewsConfig {
            page_id: std::env::var("FB_PAGE_ID").expect("FB_PAGE_ID"),
            page_token: std::env::var("FB_PAGE_TOKEN").expect("FB_PAGE_TOKEN"),
            page_name: "Zwifty Instants".to_owned(),
            page_url: "https://www.facebook.com/zwiftyinstants".to_owned(),
            poll_every: std::time::Duration::from_secs(120),
            max_age: std::time::Duration::from_secs(6 * 3600),
        };
        let posts = news::fetch(&reqwest::Client::new(), &config).await.unwrap();
        let mut rng = rng(7);
        let mut asked: Vec<String> = Vec::new();
        while let Some(question) = make(&posts, &|key| asked.iter().any(|k| k == key), &mut rng) {
            assert_eq!(question.choices.len(), CHOICES);
            assert_eq!(question.choices.iter().collect::<HashSet<_>>().len(), CHOICES, "no choice comes twice");
            println!("{} _____ {}\n    {:?} -> {}\n", question.before, question.after, question.choices, question.choices[question.answer]);
            asked.push(question.key);
        }
        println!("{} questions from {} posts", asked.len(), posts.len());
        assert!(asked.len() >= posts.len() / 2, "most stories give a question");
    }

    fn post(id: &str, message: &str) -> Post {
        Post {
            id: id.to_owned(),
            message: Some(message.to_owned()),
            full_picture: None,
            permalink_url: Some(format!("https://www.facebook.com/{id}")),
            created_time: "2026-12-26T19:31:24+0000".to_owned(),
            status_type: None,
        }
    }

    const POLICE: &str = "Police in Chattogram took 21 leaders and activists of the banned party into custody on the night of 26 December, Sohel Rana, additional deputy commissioner, said.\n\nKey numbers:\n• 12 people were taken from the Bandar area and nine from the EPZ area\n• Police personnel on duty were threatened\n\n#Chattogram #Bangladesh #Police\n\nPhoto: Example";
    const FISH: &str = "A single fishing net was reportedly pulled in carrying 260,000 kg of fish, a haul being called a fishing \"festival\". The footage shows the haul.\n\n#Bangladesh #China #Fishing\n\nVideo: Example on YouTube";
    const RAIL: &str = "Bangladesh Railway has cancelled several train services in Khulna until 31 December over security concerns.\n\nWhat changes:\n• Sundarban Express 725 is cancelled from 26 to 31 December\n• Chitra Express 764/763 is cancelled\n\n#Khulna #Bangladesh #Railway";
    const MARCH: &str = "BNP activists in Benapole held a protest march. Demonstrators raised slogans at the gathering near Jashore.\n\n#Bangladesh #Benapole #Jashore";
    const BORDER: &str = "Border guards tightened security at the corridor in Lalmonirhat on Saturday.\n\n#Lalmonirhat #Bangladesh #BGB";

    fn gaps(text: &str) -> Vec<&str> {
        number_gaps(text).into_iter().map(|(start, end)| &text[start..end]).collect()
    }

    #[test]
    fn a_story_is_read_into_lead_points_and_tags() {
        let story = read(POLICE);
        assert_eq!(story.sentences.len(), 1);
        assert!(story.sentences[0].starts_with("Police in Chattogram") && story.sentences[0].ends_with("said."));
        assert_eq!(story.points.len(), 2);
        assert!(story.points[0].starts_with("12 people"));
        assert_eq!(story.tags, ["Chattogram", "Bangladesh", "Police"]);

        let story = read(FISH);
        assert_eq!(story.sentences.len(), 2, "{:?}", story.sentences);
        assert_eq!(words_of_tag("MahiyaMahi"), "Mahiya Mahi");
        assert_eq!(words_of_tag("BGB"), "BGB");
        // An abbreviation does not end a sentence.
        assert_eq!(sentences("Station Master Md. Zakir Hossain said so. It was Friday.").len(), 2);
    }

    #[test]
    fn numbers_that_count_something_are_found() {
        assert_eq!(gaps("Police in Chattogram took 21 leaders into custody"), ["21"]);
        assert_eq!(gaps("pulled in carrying 260,000 kg of fish"), ["260,000"]);
        assert_eq!(gaps("more than 1.1 million cases, and 564 schools across 47 regions"), ["1.1", "564", "47"]);
        assert_eq!(gaps("a 34.5% rise from the previous week"), ["34.5%"]);
        assert_eq!(gaps("as the party's 48-hour blockade continued"), ["48"]);
    }

    #[test]
    fn dates_times_ranges_and_names_are_not_asked_for() {
        for text in [
            "on the night of 26 December 2026",
            "December 26 was a Saturday",
            "between 10:30am and 12:30pm on the highway",
            "from 9 am on Saturday",
            "Sundarban Express 725 is cancelled from 26 to 31 December",
            "Chitra Express 764/763 and Rangpur Battalion (51 BGB)",
            "the A(H1N1) strain and SARS-CoV-2 in the 51st week",
            "temperatures may rise by 1-2 degrees",
            "pay scale Tk 44,000-1,05,900 at Grade-9",
            "sell at a 90% to 95% discount",
            "Surah Araf, 43; Surah Hijr, 47)",
            "at No.3 during the series",
        ] {
            assert_eq!(gaps(text), Vec::<&str>::new(), "{text}");
        }
    }

    #[test]
    fn wrong_numbers_look_like_the_right_one() {
        let mut rng = rng(7);
        for (token, check) in [
            ("21", (|other: f64| (1.0..=60.0).contains(&other)) as fn(f64) -> bool),
            ("7", |other| (1.0..=16.0).contains(&other)),
            ("564", |other| (200.0..=1700.0).contains(&other)),
            ("260,000", |other| other % 10_000.0 == 0.0 && (100_000.0..=780_000.0).contains(&other)),
            ("1.1", |other| (0.5..=2.2).contains(&other)),
            ("34.5%", |other| other > 0.0 && other < 100.0),
        ] {
            let number = Number::parse(token).unwrap();
            for _ in 0..50 {
                let wrong = number.wrong_answers(&mut rng).unwrap();
                assert_eq!(wrong.len(), 3);
                for answer in &wrong {
                    assert_ne!(answer, token);
                    let parsed = Number::parse(answer).unwrap_or_else(|| panic!("{answer} for {token}"));
                    assert_eq!((parsed.decimals, parsed.percent), (number.decimals, number.percent), "{answer} for {token}");
                    assert_eq!(parsed.grouped, number.grouped || answer.contains(','), "{answer} for {token}");
                    assert!(check(parsed.value), "{answer} for {token}");
                }
                assert_eq!(wrong.iter().collect::<HashSet<_>>().len(), 3, "all different");
            }
        }
        assert_eq!(Number::parse("1,05,900"), None);
        assert_eq!(Number::parse("12,345").unwrap().write(1_234_567.0), "1,234,567");
        assert_eq!(Number::parse("6.8").unwrap().write(13.6), "13.6");
    }

    #[test]
    fn a_question_has_four_different_choices_and_one_is_right() {
        let posts = [post("1", POLICE), post("2", FISH), post("3", RAIL), post("4", MARCH), post("5", BORDER)];
        let mut rng = rng(1);
        let mut kinds = HashSet::new();
        for _ in 0..200 {
            let question = make(&posts, &|_| false, &mut rng).expect("these stories hold facts");
            assert_eq!(question.choices.len(), CHOICES);
            assert_eq!(question.choices.iter().collect::<HashSet<_>>().len(), CHOICES, "{question:?}");
            let right = &question.choices[question.answer];
            let source = posts.iter().find(|post| question.key.starts_with(&format!("{}#", post.id))).unwrap();
            let story = source.message.as_deref().unwrap();
            assert!(story.contains(&format!("{}{right}{}", question.before, question.after)), "{question:?}");
            assert!(question.link.as_deref().unwrap().ends_with(&source.id));
            // No wrong choice is also true of the story.
            let is_place = right.chars().all(|c| c.is_alphabetic() || c == ' ');
            if is_place {
                for (index, choice) in question.choices.iter().enumerate() {
                    assert!(index == question.answer || !story.contains(choice.as_str()), "{question:?}");
                }
            }
            kinds.insert(is_place);
        }
        assert_eq!(kinds.len(), 2, "both numbers and places are asked for");
    }

    #[test]
    fn a_question_is_not_asked_twice_and_they_run_out() {
        let posts = [post("1", POLICE), post("2", FISH), post("3", RAIL), post("4", MARCH), post("5", BORDER)];
        let mut rng = rng(3);
        let mut asked: Vec<String> = Vec::new();
        while let Some(question) = make(&posts, &|key| asked.iter().any(|k| k == key), &mut rng) {
            assert!(!asked.contains(&question.key));
            asked.push(question.key);
            assert!(asked.len() < 50);
        }
        // 21, 12 and 260,000; Chattogram, Khulna, Benapole and Lalmonirhat. Jashore is "near".
        assert!(asked.len() >= 7, "{asked:?}");
        // A story with nothing to ask about gives no question.
        assert_eq!(make(&[post("9", "Nothing countable happened today.\n\n#Bangladesh")], &|_| false, &mut rng), None);
    }

    #[test]
    fn a_long_sentence_is_shown_around_the_gap() {
        let long = format!("{} about 60 km south of the city {}", "word ".repeat(80), "more ".repeat(80));
        let posts = [post("1", &long)];
        let question = make(&posts, &|_| false, &mut rng(5)).unwrap();
        assert!(question.before.starts_with('…') && question.before.ends_with("about "));
        assert!(question.after.starts_with(" km south") && question.after.ends_with('…'));
        assert!(question.before.chars().count() <= SIDE_LIMIT + 1 && question.after.chars().count() <= SIDE_LIMIT + 1);
    }

    #[test]
    fn everyone_answers_once_while_the_question_is_open() {
        let games = Games::default();
        let message = serenity::MessageId::new(10);
        let pick = |user: u64, choice| Pick { user: serenity::UserId::new(user), roles: Vec::new(), choice };

        assert_eq!(games.answer(message, pick(1, 0)), Answered::Closed);
        games.open(message);
        assert_eq!(games.answer(message, pick(1, 2)), Answered::Recorded);
        assert_eq!(games.answer(message, pick(1, 3)), Answered::Already);
        assert_eq!(games.answer(message, pick(2, 3)), Answered::Recorded);
        let picks = games.close(message);
        assert_eq!(picks.iter().map(|p| (p.user.get(), p.choice)).collect::<Vec<_>>(), [(1, 2), (2, 3)]);
        assert_eq!(games.answer(message, pick(3, 0)), Answered::Closed);
    }

    #[test]
    fn one_question_at_a_time_in_a_channel_and_servers_remember_theirs() {
        let games = Games::default();
        let channel = serenity::ChannelId::new(5);
        let turn = games.take_turn(channel).expect("the channel is free");
        assert!(games.take_turn(channel).is_none());
        assert!(games.take_turn(serenity::ChannelId::new(6)).is_some());
        drop(turn);
        assert!(games.take_turn(channel).is_some());

        let (here, there) = (serenity::GuildId::new(1), serenity::GuildId::new(2));
        games.remember(here, "a");
        assert!(games.was_asked(here, "a") && !games.was_asked(there, "a"));
        for number in 0..REMEMBERED {
            games.remember(here, &format!("q{number}"));
        }
        assert!(!games.was_asked(here, "a"), "old questions may come back");
    }
}
