//! The pictures the bot draws: a member's rank card and the welcome card.
//!
//! Each card is written as SVG and turned into a PNG with resvg. Only the fonts in
//! `assets/fonts` are used, so a card looks the same on every machine.

use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Context as _, Result};
use base64::Engine as _;
use poise::serenity_prelude as serenity;
use resvg::{tiny_skia, usvg};

const REGULAR: &[u8] = include_bytes!("../assets/fonts/NotoSans-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../assets/fonts/NotoSans-Bold.ttf");
const BLACK: &[u8] = include_bytes!("../assets/fonts/NotoSans-Black.ttf");
const BENGALI: &[u8] = include_bytes!("../assets/fonts/NotoSansBengali-Bold.ttf");

const FONT_FAMILY: &str = "Noto Sans, Noto Sans Bengali";
const INK: &str = "#0F0F10";
const YELLOW: &str = "#FFD60A";
const WHITE: &str = "#FAFAFA";
const MUTED: &str = "#A1A1AA";
const DIM: &str = "#71717A";
const TRACK: &str = "#27272A";

static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut fonts = usvg::fontdb::Database::new();
    for font in [REGULAR, BOLD, BLACK, BENGALI] {
        fonts.load_font_data(font.to_vec());
    }
    Arc::new(fonts)
});

/// The same fonts, opened for measuring. Latin first, then Bengali.
static FACES: LazyLock<Vec<ttf_parser::Face<'static>>> = LazyLock::new(|| {
    [BOLD, BENGALI].into_iter().filter_map(|font| ttf_parser::Face::parse(font, 0).ok()).collect()
});

pub struct RankCard<'a> {
    pub name: &'a str,
    /// The member's picture as PNG, JPEG, GIF or WebP bytes. Without one, their initial is drawn.
    pub avatar: Option<&'a [u8]>,
    pub level: u64,
    /// 1 = first on the server.
    pub rank: u64,
    pub xp_into_level: u64,
    pub level_size: u64,
    pub total_xp: u64,
}

pub struct WelcomeCard<'a> {
    pub name: &'a str,
    pub avatar: Option<&'a [u8]>,
    pub server: &'a str,
    /// The new member is the server's this-many-th member.
    pub member_number: u64,
}

pub const RANK_FILE: &str = "rank.png";
pub const WELCOME_FILE: &str = "welcome.png";
/// A 256-pixel avatar is far smaller than this; anything larger is not what was asked for.
const AVATAR_LIMIT: usize = 2 * 1024 * 1024;

/// A member's picture for a card, or `None` when it cannot be had: the card then shows their
/// initial.
pub async fn download_avatar(http: &reqwest::Client, user: &serenity::User) -> Option<Vec<u8>> {
    let address = match &user.avatar {
        Some(hash) => format!("https://cdn.discordapp.com/avatars/{}/{hash}.png?size=256", user.id),
        None => user.default_avatar_url(),
    };
    let response = http.get(address).timeout(Duration::from_secs(10)).send().await.ok()?.error_for_status().ok()?;
    let bytes = response.bytes().await.ok()?;
    (bytes.len() <= AVATAR_LIMIT).then(|| bytes.to_vec())
}

impl RankCard<'_> {
    /// Draws the card and returns it as a PNG. Takes a few milliseconds of processor time, so
    /// call it from `spawn_blocking`.
    pub fn png(&self) -> Result<Vec<u8>> {
        render(&self.svg())
    }

    fn svg(&self) -> String {
        const BAR: (f32, f32, f32, f32) = (285.0, 190.0, 420.0, 24.0);
        let (name, name_size) = fit(self.name, 420.0, 46.0, 30.0);
        let done = (self.xp_into_level as f32 / self.level_size.max(1) as f32).clamp(0.0, 1.0);
        let (into, size) = (grouped(self.xp_into_level), grouped(self.level_size));
        // The total sits at the right end of the line under the bar, when the numbers leave room.
        let progress_line = format!("{into} / {size} XP to level {}", self.level + 1);
        let total_line = format!("{} XP in all", grouped(self.total_xp));
        let total = if width(&progress_line, 21.0) + width(&total_line, 21.0) + 30.0 <= BAR.2 {
            format!(r##"<text x="705" y="252" text-anchor="end" font-size="21" fill="{DIM}">{total_line}</text>"##)
        } else {
            String::new()
        };
        let level = self.level.to_string();
        let level_size = match level.len() {
            0..=2 => 124,
            3 => 92,
            _ => 68,
        };
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="1000" height="300" viewBox="0 0 1000 300" font-family="{FONT_FAMILY}">
  <defs>
    <clipPath id="card"><rect width="1000" height="300" rx="36"/></clipPath>
    <clipPath id="avatar"><circle cx="150" cy="150" r="92"/></clipPath>
    <clipPath id="bar"><rect x="{bar_x}" y="{bar_y}" width="{bar_width}" height="{bar_height}" rx="12"/></clipPath>
  </defs>
  <g clip-path="url(#card)">
    <rect width="1000" height="300" fill="{INK}"/>
    <polygon points="792,0 1000,0 1000,300 732,300" fill="{YELLOW}"/>
    <polygon points="768,0 780,0 720,300 708,300" fill="{YELLOW}" opacity="0.35"/>
  </g>
  {avatar}
  <circle cx="150" cy="150" r="101" fill="none" stroke="{YELLOW}" stroke-width="6"/>
  <text x="285" y="76" font-weight="700" font-size="17" letter-spacing="5" fill="{DIM}">ZWIFTY  ·  <tspan fill="{YELLOW}">RANK #{rank}</tspan></text>
  <text x="285" y="{name_y}" font-weight="700" font-size="{name_size}" fill="{WHITE}">{name}</text>
  <g clip-path="url(#bar)">
    <rect x="{bar_x}" y="{bar_y}" width="{bar_width}" height="{bar_height}" fill="{TRACK}"/>
    <rect x="{bar_x}" y="{bar_y}" width="{filled}" height="{bar_height}" rx="12" fill="{YELLOW}"/>
  </g>
  <text x="285" y="252" font-size="21" fill="{MUTED}"><tspan font-weight="700" fill="{WHITE}">{into}</tspan> / {size} XP to level {next}</text>
  {total}
  <text x="872" y="100" text-anchor="middle" font-weight="700" font-size="21" letter-spacing="7" fill="{INK}">LEVEL</text>
  <text x="868" y="{level_y}" text-anchor="middle" font-weight="900" font-size="{level_size}" fill="{INK}">{level}</text>
</svg>"##,
            bar_x = BAR.0,
            bar_y = BAR.1,
            bar_width = BAR.2,
            bar_height = BAR.3,
            // A bar that has started shows at least its round end.
            filled = if done > 0.0 { (BAR.2 * done).max(BAR.3) } else { 0.0 },
            avatar = avatar(self.avatar, self.name, 150.0, 150.0, 92.0),
            rank = grouped(self.rank),
            name = escape(&name),
            name_y = 136.0 + (name_size - 46.0) * 0.3,
            into = into,
            size = size,
            next = self.level + 1,
            total = total,
            level_y = 150.0 + level_size as f32 * 0.5 + 12.0,
        )
    }
}

impl WelcomeCard<'_> {
    /// Draws the card and returns it as a PNG. Call it from `spawn_blocking`.
    pub fn png(&self) -> Result<Vec<u8>> {
        render(&self.svg())
    }

    fn svg(&self) -> String {
        let (name, name_size) = fit(self.name, 530.0, 50.0, 30.0);
        let (place, place_size) =
            fit(&format!("Member #{} of {}", grouped(self.member_number), printable(self.server)), 530.0, 24.0, 18.0);
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="1000" height="360" viewBox="0 0 1000 360" font-family="{FONT_FAMILY}">
  <defs>
    <clipPath id="card"><rect width="1000" height="360" rx="36"/></clipPath>
    <clipPath id="avatar"><circle cx="250" cy="180" r="104"/></clipPath>
  </defs>
  <g clip-path="url(#card)">
    <rect width="1000" height="360" fill="{INK}"/>
    <polygon points="0,0 296,0 206,360 0,360" fill="{YELLOW}"/>
    <polygon points="314,0 326,0 236,360 224,360" fill="{YELLOW}" opacity="0.35"/>
    <text x="22" y="338" font-weight="900" font-size="150" fill="{INK}" opacity="0.10">Z</text>
  </g>
  <circle cx="250" cy="180" r="120" fill="{INK}"/>
  {avatar}
  <circle cx="250" cy="180" r="111" fill="none" stroke="{YELLOW}" stroke-width="5"/>
  <text x="418" y="146" font-weight="900" font-size="66" letter-spacing="5" fill="{YELLOW}">WELCOME</text>
  <text x="420" y="{name_y}" font-weight="700" font-size="{name_size}" fill="{WHITE}">{name}</text>
  <text x="420" y="264" font-size="{place_size}" fill="{MUTED}">{place}</text>
</svg>"##,
            avatar = avatar(self.avatar, self.name, 250.0, 180.0, 104.0),
            name = escape(&name),
            name_y = 212.0 + (name_size - 50.0) * 0.3,
            place = escape(&place),
        )
    }
}

fn render(svg: &str) -> Result<Vec<u8>> {
    let options = usvg::Options { fontdb: FONTS.clone(), font_family: "Noto Sans".to_owned(), ..Default::default() };
    let tree = usvg::Tree::from_str(svg, &options).context("the card's drawing is not valid")?;
    let size = tree.size().to_int_size();
    let mut pixels = tiny_skia::Pixmap::new(size.width(), size.height()).context("the card has no size")?;
    resvg::render(&tree, tiny_skia::Transform::default(), &mut pixels.as_mut());
    pixels.encode_png().context("the card could not be saved as a PNG")
}

/// The member's picture in a circle. A picture that is missing or in an unknown format gives a
/// grey circle with their initial.
fn avatar(picture: Option<&[u8]>, name: &str, x: f32, y: f32, radius: f32) -> String {
    match picture.and_then(|bytes| Some((image_type(bytes)?, bytes))) {
        Some((kind, bytes)) => format!(
            r##"<image x="{left}" y="{top}" width="{side}" height="{side}" preserveAspectRatio="xMidYMid slice" clip-path="url(#avatar)" xlink:href="data:{kind};base64,{data}"/>"##,
            left = x - radius,
            top = y - radius,
            side = radius * 2.0,
            data = base64::engine::general_purpose::STANDARD.encode(bytes),
        ),
        None => {
            let initial: String = printable(name).chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            format!(
                r##"<circle cx="{x}" cy="{y}" r="{radius}" fill="{TRACK}"/><text x="{x}" y="{baseline}" text-anchor="middle" font-weight="700" font-size="{size}" fill="{WHITE}">{initial}</text>"##,
                baseline = y + radius * 0.3,
                size = radius * 0.9,
                initial = escape(&initial),
            )
        }
    }
}

fn image_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// The glyph for a character, in the first font that has one.
fn glyph(character: char) -> Option<(&'static ttf_parser::Face<'static>, ttf_parser::GlyphId)> {
    FACES.iter().find_map(|face| Some((face, face.glyph_index(character)?)))
}

/// The text with only what the fonts can draw, on one line. Emoji and other characters without a
/// glyph would show as empty boxes, so they are left out.
fn printable(text: &str) -> String {
    let kept: String = text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| glyph(*c).is_some()).collect();
    let tidy = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if tidy.is_empty() { "Member".to_owned() } else { tidy }
}

/// Roughly how wide the text is in bold at `size` pixels. Good enough to decide what fits.
fn width(text: &str, size: f32) -> f32 {
    text.chars()
        .filter_map(glyph)
        .map(|(face, id)| f32::from(face.glyph_hor_advance(id).unwrap_or(0)) / f32::from(face.units_per_em()) * size)
        .sum()
}

/// Makes text fit in `room` pixels: first by shrinking it from `largest` down to `smallest`,
/// then by cutting it. Returns the text to draw and its size.
fn fit(text: &str, room: f32, largest: f32, smallest: f32) -> (String, f32) {
    let text = printable(text);
    let natural = width(&text, largest);
    if natural <= room {
        return (text, largest);
    }
    let size = (largest * room / natural).floor().max(smallest);
    if width(&text, size) <= room {
        return (text, size);
    }
    let mut cut = String::new();
    for character in text.chars() {
        if width(&format!("{cut}{character}…"), size) > room {
            break;
        }
        cut.push(character);
    }
    (format!("{}…", cut.trim_end()), size)
}

fn escape(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => safe.push_str("&amp;"),
            '<' => safe.push_str("&lt;"),
            '>' => safe.push_str("&gt;"),
            '"' => safe.push_str("&quot;"),
            '\'' => safe.push_str("&apos;"),
            c if c.is_control() => {}
            c => safe.push(c),
        }
    }
    safe
}

/// `12,345`.
pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size_of(png: &[u8]) -> (u32, u32) {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let field = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        (field(16), field(20))
    }

    fn sample_rank<'a>(name: &'a str, avatar: Option<&'a [u8]>) -> RankCard<'a> {
        RankCard { name, avatar, level: 12, rank: 3, xp_into_level: 640, level_size: 1420, total_xp: 9_875 }
    }

    #[test]
    fn both_cards_are_drawn_as_pngs_of_the_right_size() {
        let rank = sample_rank("Shimul", None).png().unwrap();
        assert_eq!(size_of(&rank), (1000, 300));
        let welcome =
            WelcomeCard { name: "Shimul", avatar: None, server: "Zwifty Lounge", member_number: 1_284 }.png().unwrap();
        assert_eq!(size_of(&welcome), (1000, 360));
    }

    #[test]
    fn hostile_and_odd_names_are_drawn_too() {
        for name in ["<script>&\"'</script>", "", "🔥🔥🔥", "রহিম উদ্দিন", "a\u{0}b\nc", &"W".repeat(300)] {
            let png = sample_rank(name, Some(b"not a picture")).png().unwrap();
            assert_eq!(size_of(&png), (1000, 300), "{name:?}");
        }
    }

    #[test]
    fn a_real_picture_is_put_on_the_card() {
        // A 2x2 red PNG, made with the same library.
        let mut red = tiny_skia::Pixmap::new(2, 2).unwrap();
        red.fill(tiny_skia::Color::from_rgba8(255, 0, 0, 255));
        let red = red.encode_png().unwrap();
        let with = sample_rank("Shimul", Some(&red)).png().unwrap();
        let card = tiny_skia::Pixmap::decode_png(&with).unwrap();
        let centre = card.pixel(150, 150).unwrap();
        assert_eq!((centre.red(), centre.green(), centre.blue()), (255, 0, 0));
    }

    #[test]
    fn names_shrink_before_they_are_cut() {
        assert_eq!(fit("Rafi", 420.0, 46.0, 30.0), ("Rafi".to_owned(), 46.0));
        let (text, size) = fit("A fairly long display name", 420.0, 46.0, 30.0);
        assert_eq!(text, "A fairly long display name");
        assert!((30.0..46.0).contains(&size));
        let (text, size) = fit(&"W".repeat(80), 420.0, 46.0, 30.0);
        assert!(text.ends_with('…') && text.chars().count() < 80);
        assert_eq!(size, 30.0);
        assert!(width(&text, size) <= 420.0);
    }

    #[test]
    fn only_drawable_characters_are_kept() {
        assert_eq!(printable("  Rafi 🔥\n the   2nd "), "Rafi the 2nd");
        assert_eq!(printable("রহিম"), "রহিম");
        assert_eq!(printable("🔥"), "Member");
        assert_eq!(escape("a<b & \"c\""), "a&lt;b &amp; &quot;c&quot;");
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }

    /// Writes sample cards to the folder named in CARD_SAMPLES, to look at them.
    #[test]
    #[ignore = "writes picture files"]
    fn write_samples() {
        let folder = std::path::PathBuf::from(std::env::var("CARD_SAMPLES").expect("CARD_SAMPLES"));
        let avatar = std::env::var("CARD_AVATAR").ok().map(|path| std::fs::read(path).unwrap());
        let avatar = avatar.as_deref();
        std::fs::create_dir_all(&folder).unwrap();
        let save = |name: &str, png: Vec<u8>| std::fs::write(folder.join(name), png).unwrap();
        save("rank.png", sample_rank("Shimul", avatar).png().unwrap());
        save(
            "rank-new.png",
            RankCard { name: "রহিম উদ্দিন", avatar: None, level: 0, rank: 1_204, xp_into_level: 0, level_size: 100, total_xp: 0 }
                .png()
                .unwrap(),
        );
        save(
            "rank-long.png",
            RankCard {
                name: "An Extremely Long Display Name That Goes On",
                avatar,
                level: 104,
                rank: 1,
                xp_into_level: 61_000,
                level_size: 61_100,
                total_xp: 2_345_678,
            }
            .png()
            .unwrap(),
        );
        save("welcome.png", WelcomeCard { name: "Shimul", avatar, server: "Zwifty Lounge", member_number: 1_284 }.png().unwrap());
        save(
            "welcome-long.png",
            WelcomeCard {
                name: "An Extremely Long Display Name That Goes On",
                avatar: None,
                server: "The Server With A Very Long Name For Testing Purposes Only",
                member_number: 12,
            }
            .png()
            .unwrap(),
        );
    }
}
