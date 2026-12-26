//! Small helpers for text shown in Discord.

use std::time::Duration;

/// Cuts text to at most `max` characters, ending in an ellipsis when something was cut.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// Makes text from outside (a video title, a station name) safe to show inside a message:
/// one line, no Markdown, no mentions, at most `max` characters.
pub fn clean(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut safe = String::with_capacity(one_line.len());
    for c in truncate(&one_line, max).chars() {
        match c {
            '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '[' | ']' | '(' | ')' | '#' => {
                safe.push('\\');
                safe.push(c);
            }
            // A zero-width space after @ stops @everyone and friends from pinging.
            '@' => safe.push_str("@\u{200b}"),
            _ => safe.push(c),
        }
    }
    safe
}

/// `3:07`, or `1:02:03` from an hour up.
pub fn clock(duration: Duration) -> String {
    let total = duration.as_secs();
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_counts_characters_not_bytes() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("বাংলাদেশ সংবাদ", 5), "বাংল…");
        assert_eq!(truncate("one two three", 8), "one two…");
        assert_eq!(truncate("exactly10!", 10), "exactly10!");
    }

    #[test]
    fn clean_defuses_markdown_and_mentions() {
        assert_eq!(clean("**bold** _x_", 50), "\\*\\*bold\\*\\* \\_x\\_");
        assert_eq!(clean("hi @everyone", 50), "hi @\u{200b}everyone");
        assert_eq!(clean("[click](http://x)", 50), "\\[click\\]\\(http://x\\)");
        assert_eq!(clean("two\nlines\t here", 50), "two lines here");
    }

    #[test]
    fn clock_reads_like_a_player() {
        assert_eq!(clock(Duration::from_secs(7)), "0:07");
        assert_eq!(clock(Duration::from_secs(187)), "3:07");
        assert_eq!(clock(Duration::from_secs(3723)), "1:02:03");
    }
}
