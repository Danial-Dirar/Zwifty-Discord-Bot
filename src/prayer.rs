//! Prayer times, worked out from where the sun stands. Pure maths: no network, no clock.
//!
//! The method is the one used across Bangladesh: Fajr and Isha when the sun is 18° below the
//! horizon (University of Islamic Sciences, Karachi) and the Hanafi Asr, when a shadow is twice
//! as long as what casts it. The formulas are the well-known ones from praytimes.org. A mosque's
//! printed timetable can differ by a minute or two.

use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone as _, Utc, Weekday};

/// Sun below the horizon at Fajr and at Isha, in degrees.
const TWILIGHT_ANGLE: f64 = 18.0;
/// The sun's upper edge touches the horizon, seen through the air.
const HORIZON_ANGLE: f64 = 0.833;
/// Hanafi: Asr starts when a shadow is this many times its object, plus the noon shadow.
const ASR_SHADOW: f64 = 2.0;
/// Bangladesh keeps one clock all year: UTC+6.
const UTC_OFFSET_HOURS: i32 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prayer {
    Fajr,
    Dhuhr,
    Asr,
    Maghrib,
    Isha,
}

impl Prayer {
    pub const ALL: [Prayer; 5] = [Prayer::Fajr, Prayer::Dhuhr, Prayer::Asr, Prayer::Maghrib, Prayer::Isha];

    /// On a Friday the noon prayer is Jummah.
    pub fn name(self, friday: bool) -> &'static str {
        match self {
            Prayer::Fajr => "Fajr",
            Prayer::Dhuhr if friday => "Jummah",
            Prayer::Dhuhr => "Dhuhr",
            Prayer::Asr => "Asr",
            Prayer::Maghrib => "Maghrib",
            Prayer::Isha => "Isha",
        }
    }

    /// "ফজরের", as in "ফজরের নামাজের সময় হয়েছে".
    pub fn bangla_of(self, friday: bool) -> &'static str {
        match self {
            Prayer::Fajr => "ফজরের",
            Prayer::Dhuhr if friday => "জুমার",
            Prayer::Dhuhr => "যোহরের",
            Prayer::Asr => "আসরের",
            Prayer::Maghrib => "মাগরিবের",
            Prayer::Isha => "এশার",
        }
    }
}

/// The eight divisional cities. A server picks the one nearest to its members.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, poise::ChoiceParameter)]
pub enum City {
    #[default]
    Dhaka,
    #[name = "Chattogram"]
    #[name = "Chittagong"]
    Chattogram,
    Rajshahi,
    Khulna,
    #[name = "Barishal"]
    #[name = "Barisal"]
    Barishal,
    Sylhet,
    Rangpur,
    Mymensingh,
}

impl City {
    const ALL: [City; 8] = [
        City::Dhaka,
        City::Chattogram,
        City::Rajshahi,
        City::Khulna,
        City::Barishal,
        City::Sylhet,
        City::Rangpur,
        City::Mymensingh,
    ];

    /// How the city is written in the database.
    pub fn key(self) -> &'static str {
        match self {
            City::Dhaka => "dhaka",
            City::Chattogram => "chattogram",
            City::Rajshahi => "rajshahi",
            City::Khulna => "khulna",
            City::Barishal => "barishal",
            City::Sylhet => "sylhet",
            City::Rangpur => "rangpur",
            City::Mymensingh => "mymensingh",
        }
    }

    /// Reads a saved key. Anything unknown is Dhaka.
    pub fn from_key(key: &str) -> Self {
        Self::ALL.into_iter().find(|city| city.key() == key).unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            City::Dhaka => "Dhaka",
            City::Chattogram => "Chattogram",
            City::Rajshahi => "Rajshahi",
            City::Khulna => "Khulna",
            City::Barishal => "Barishal",
            City::Sylhet => "Sylhet",
            City::Rangpur => "Rangpur",
            City::Mymensingh => "Mymensingh",
        }
    }

    /// Latitude and longitude in degrees.
    fn coordinates(self) -> (f64, f64) {
        match self {
            City::Dhaka => (23.8103, 90.4125),
            City::Chattogram => (22.3569, 91.7832),
            City::Rajshahi => (24.3745, 88.6042),
            City::Khulna => (22.8456, 89.5403),
            City::Barishal => (22.7010, 90.3535),
            City::Sylhet => (24.8949, 91.8687),
            City::Rangpur => (25.7439, 89.2752),
            City::Mymensingh => (24.7471, 90.4203),
        }
    }
}

/// The clock all the cities share.
pub fn local_zone() -> FixedOffset {
    FixedOffset::east_opt(UTC_OFFSET_HOURS * 3600).expect("six hours is a valid offset")
}

/// The five prayers of one day in one city, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Day {
    pub date: NaiveDate,
    pub times: [(Prayer, DateTime<FixedOffset>); 5],
}

impl Day {
    pub fn is_friday(&self) -> bool {
        self.date.weekday() == Weekday::Fri
    }
}

pub fn day(date: NaiveDate, city: City) -> Day {
    let (latitude, longitude) = city.coordinates();
    // The sun's position is looked up for the moment each prayer is expected, counted in days
    // from local midnight.
    let midnight = julian_day(date) - longitude / (15.0 * 24.0);
    let noon = |day_part: f64| fix_hour(12.0 - sun(midnight + day_part).equation_of_time);
    // Hours between noon and the sun standing `angle` degrees below the horizon.
    let from_noon = |angle: f64, day_part: f64| {
        let declination = sun(midnight + day_part).declination;
        let cosine = (-sin(angle) - sin(declination) * sin(latitude)) / (cos(declination) * cos(latitude));
        cosine.clamp(-1.0, 1.0).acos().to_degrees() / 15.0
    };
    let asr = {
        let day_part = 13.0 / 24.0;
        let declination = sun(midnight + day_part).declination;
        // How high the sun stands when a shadow has the Asr length.
        let height = (1.0 / (ASR_SHADOW + tan((latitude - declination).abs()))).atan().to_degrees();
        noon(day_part) + from_noon(-height, day_part)
    };
    let sun_time = [
        noon(5.0 / 24.0) - from_noon(TWILIGHT_ANGLE, 5.0 / 24.0),
        noon(12.0 / 24.0),
        asr,
        noon(18.0 / 24.0) + from_noon(HORIZON_ANGLE, 18.0 / 24.0),
        noon(18.0 / 24.0) + from_noon(TWILIGHT_ANGLE, 18.0 / 24.0),
    ];

    let zone = local_zone();
    let start = zone
        .from_local_datetime(&date.and_time(NaiveTime::MIN))
        .single()
        .expect("a fixed offset has no gaps");
    let times = std::array::from_fn(|index| {
        // From the sun's own time at this longitude to the clock, to the nearest minute.
        let clock_hours = sun_time[index] + f64::from(UTC_OFFSET_HOURS) - longitude / 15.0;
        (Prayer::ALL[index], start + Duration::minutes((clock_hours * 60.0).round() as i64))
    });
    Day { date, times }
}

/// The prayer whose time has just come: it started at most `grace` ago and is later than the
/// last one announced (`last_announced`, unix seconds). The last part says whether it is a
/// Friday.
pub fn due(
    now: DateTime<Utc>,
    city: City,
    last_announced: i64,
    grace: Duration,
) -> Option<(Prayer, DateTime<FixedOffset>, bool)> {
    let today = day(now.with_timezone(&local_zone()).date_naive(), city);
    today
        .times
        .into_iter()
        .rev()
        .find(|(_, at)| *at <= now && now.signed_duration_since(*at) <= grace)
        .filter(|(_, at)| at.timestamp() > last_announced)
        .map(|(prayer, at)| (prayer, at, today.is_friday()))
}

/// The next prayer after `now`: later today, or tomorrow's Fajr. The last part says whether its
/// day is a Friday.
pub fn next(now: DateTime<Utc>, city: City) -> (Prayer, DateTime<FixedOffset>, bool) {
    let date = now.with_timezone(&local_zone()).date_naive();
    let today = day(date, city);
    if let Some((prayer, at)) = today.times.into_iter().find(|(_, at)| *at > now) {
        return (prayer, at, today.is_friday());
    }
    let tomorrow = day(date.succ_opt().unwrap_or(date), city);
    let (prayer, at) = tomorrow.times[0];
    (prayer, at, tomorrow.is_friday())
}

/// `5:20 PM`.
pub fn clock(at: DateTime<FixedOffset>) -> String {
    at.format("%-I:%M %p").to_string()
}

struct Sun {
    /// Degrees north of the equator.
    declination: f64,
    /// Hours the sundial runs ahead of the clock.
    equation_of_time: f64,
}

fn sun(julian_day: f64) -> Sun {
    let days = julian_day - 2_451_545.0;
    let anomaly = fix_angle(357.529 + 0.985_600_28 * days);
    let mean_longitude = fix_angle(280.459 + 0.985_647_36 * days);
    let longitude = fix_angle(mean_longitude + 1.915 * sin(anomaly) + 0.020 * sin(2.0 * anomaly));
    let tilt = 23.439 - 0.000_000_36 * days;
    let right_ascension = (cos(tilt) * sin(longitude)).atan2(cos(longitude)).to_degrees() / 15.0;
    Sun {
        declination: (sin(tilt) * sin(longitude)).asin().to_degrees(),
        equation_of_time: mean_longitude / 15.0 - fix_hour(right_ascension),
    }
}

fn julian_day(date: NaiveDate) -> f64 {
    let (mut year, mut month) = (f64::from(date.year()), f64::from(date.month()));
    if month <= 2.0 {
        year -= 1.0;
        month += 12.0;
    }
    let century = (year / 100.0).floor();
    let leap_fix = 2.0 - century + (century / 4.0).floor();
    (365.25 * (year + 4716.0)).floor() + (30.6001 * (month + 1.0)).floor() + f64::from(date.day()) + leap_fix - 1524.5
}

fn sin(degrees: f64) -> f64 {
    degrees.to_radians().sin()
}

fn cos(degrees: f64) -> f64 {
    degrees.to_radians().cos()
}

fn tan(degrees: f64) -> f64 {
    degrees.to_radians().tan()
}

fn fix_angle(degrees: f64) -> f64 {
    degrees.rem_euclid(360.0)
}

fn fix_hour(hours: f64) -> f64 {
    hours.rem_euclid(24.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn minutes_apart(found: DateTime<FixedOffset>, expected: &str) -> i64 {
        let expected = NaiveTime::parse_from_str(expected, "%H:%M").unwrap();
        (found.time() - expected).num_minutes().abs()
    }

    /// The expected times are what api.aladhan.com gives for the same place, day and method
    /// (Karachi, Hanafi).
    #[test]
    fn times_match_a_published_timetable() {
        let cases = [
            (City::Dhaka, date(2026, 12, 27), ["05:18", "11:59", "15:44", "17:20", "18:40"]),
            (City::Sylhet, date(2026, 6, 21), ["03:35", "11:54", "16:37", "18:45", "20:14"]),
        ];
        for (city, date, expected) in cases {
            let day = day(date, city);
            for ((prayer, at), expected) in day.times.into_iter().zip(expected) {
                assert!(minutes_apart(at, expected) <= 1, "{city:?} {prayer:?}: {at} is not {expected}");
                assert_eq!(at.date_naive(), date);
            }
        }
    }

    #[test]
    fn the_prayers_of_every_day_come_in_order() {
        let mut date = date(2026, 1, 1);
        while date.year() == 2026 {
            for city in City::ALL {
                let times = day(date, city).times;
                assert!(times.windows(2).all(|pair| pair[0].1 < pair[1].1), "{city:?} {date}");
            }
            date = date.succ_opt().unwrap();
        }
    }

    #[test]
    fn a_prayer_is_due_once_and_only_shortly_after_its_time() {
        let day = day(date(2026, 12, 27), City::Dhaka);
        let (_, maghrib) = day.times[3];
        let grace = Duration::minutes(10);
        let at = |minutes: i64| (maghrib + Duration::minutes(minutes)).with_timezone(&Utc);

        assert_eq!(due(at(-1), City::Dhaka, 0, grace), None);
        assert_eq!(due(at(0), City::Dhaka, 0, grace), Some((Prayer::Maghrib, maghrib, false)));
        assert_eq!(due(at(9), City::Dhaka, 0, grace), Some((Prayer::Maghrib, maghrib, false)));
        // Announced already.
        assert_eq!(due(at(9), City::Dhaka, maghrib.timestamp(), grace), None);
        // The bot was down for too long: the reminder would come too late to help.
        assert_eq!(due(at(11), City::Dhaka, 0, grace), None);
    }

    #[test]
    fn next_rolls_over_to_tomorrows_fajr_and_friday_noon_is_jummah() {
        // 27 December 2026 is a Sunday.
        let sunday = day(date(2026, 12, 27), City::Dhaka);
        let after_isha = (sunday.times[4].1 + Duration::minutes(1)).with_timezone(&Utc);
        let (prayer, at, friday) = next(after_isha, City::Dhaka);
        assert_eq!((prayer, at.date_naive(), friday), (Prayer::Fajr, date(2026, 12, 28), false));

        let friday = day(date(2027, 1, 1), City::Dhaka);
        assert!(friday.is_friday());
        let before_noon = (friday.times[1].1 - Duration::minutes(5)).with_timezone(&Utc);
        let (prayer, _, is_friday) = next(before_noon, City::Dhaka);
        assert_eq!(prayer.name(is_friday), "Jummah");
        assert_eq!(Prayer::Asr.name(true), "Asr");
    }

    #[test]
    fn cities_are_saved_and_read_back() {
        for city in City::ALL {
            assert_eq!(City::from_key(city.key()), city);
        }
        assert_eq!(City::from_key("atlantis"), City::Dhaka);
        assert_eq!(clock(day(date(2026, 12, 27), City::Dhaka).times[3].1), "5:20 PM");
    }
}
