//! Client for Radio Browser (https://www.radio-browser.info), a free community list of tens of
//! thousands of internet radio stations from every country.

use std::{sync::RwLock, time::Duration};

use anyhow::{Result, anyhow};
use serde::Deserialize;

/// Used until the live server list has been fetched, and again when that fetch fails.
const FALLBACK_SERVERS: &[&str] = &["de1.api.radio-browser.info", "fi1.api.radio-browser.info"];
const SERVER_LIST_URL: &str = "https://all.api.radio-browser.info/json/servers";

#[derive(Debug, Clone, Deserialize)]
pub struct Station {
    pub stationuuid: String,
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub url_resolved: String,
    #[serde(default)]
    pub homepage: String,
    #[serde(default)]
    pub favicon: String,
    #[serde(default)]
    pub tags: String,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub countrycode: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub codec: String,
    #[serde(default)]
    pub bitrate: u32,
}

impl Station {
    /// The address to play: the resolved one (playlists already followed) when there is one.
    pub fn stream_url(&self) -> &str {
        if self.url_resolved.trim().is_empty() { self.url.trim() } else { self.url_resolved.trim() }
    }

    pub fn display_name(&self) -> String {
        let name = self.name.trim();
        if name.is_empty() { "Unnamed station".to_owned() } else { name.to_owned() }
    }

    /// One line of detail, for example `GB · MP3 128 kbps · news, talk`.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.countrycode.is_empty() {
            parts.push(self.countrycode.to_uppercase());
        }
        match (self.codec.is_empty(), self.bitrate) {
            (false, 0) => parts.push(self.codec.clone()),
            (false, kbps) => parts.push(format!("{} {kbps} kbps", self.codec)),
            (true, 0) => {}
            (true, kbps) => parts.push(format!("{kbps} kbps")),
        }
        let tags: Vec<&str> = self.tags.split(',').map(str::trim).filter(|t| !t.is_empty()).take(3).collect();
        if !tags.is_empty() {
            parts.push(tags.join(", "));
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Default, Clone)]
pub struct Search<'a> {
    pub name: Option<&'a str>,
    /// Two-letter country code, for example `BD`.
    pub country_code: Option<&'a str>,
    pub tag: Option<&'a str>,
    pub limit: u32,
}

#[derive(Deserialize)]
struct Server {
    name: String,
}

pub struct RadioBrowser {
    http: reqwest::Client,
    servers: RwLock<Vec<String>>,
}

impl RadioBrowser {
    pub fn new(http: reqwest::Client) -> Self {
        Self { http, servers: RwLock::new(Vec::new()) }
    }

    async fn servers(&self) -> Vec<String> {
        {
            let known = self.servers.read().unwrap_or_else(|p| p.into_inner());
            if !known.is_empty() {
                return known.clone();
            }
        }
        let mut found = match self.fetch_servers().await {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => FALLBACK_SERVERS.iter().map(|s| (*s).to_owned()).collect(),
            Err(error) => {
                tracing::warn!(%error, "could not list Radio Browser servers; using the built-in ones");
                // Not stored: the next call tries the list again.
                return FALLBACK_SERVERS.iter().map(|s| (*s).to_owned()).collect();
            }
        };
        found.dedup();
        *self.servers.write().unwrap_or_else(|p| p.into_inner()) = found.clone();
        found
    }

    async fn fetch_servers(&self) -> Result<Vec<String>> {
        let list: Vec<Server> = self
            .http
            .get(SERVER_LIST_URL)
            .timeout(Duration::from_secs(8))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut names: Vec<String> = list.into_iter().map(|s| s.name).collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// Asks each known server in turn until one answers.
    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        timeout: Duration,
    ) -> Result<T> {
        let mut last_error = anyhow!("no Radio Browser server is known");
        for server in self.servers().await {
            let request = self.http.get(format!("https://{server}/json/{path}")).query(query).timeout(timeout);
            let answer = async { request.send().await?.error_for_status()?.json::<T>().await }.await;
            match answer {
                Ok(value) => return Ok(value),
                Err(error) => {
                    tracing::warn!(%server, %error, "Radio Browser request failed");
                    last_error = error.into();
                }
            }
        }
        Err(last_error.context("the radio directory did not answer"))
    }

    /// Stations that work right now, most listened first.
    pub async fn search(&self, search: Search<'_>, timeout: Duration) -> Result<Vec<Station>> {
        let mut query = vec![
            ("hidebroken", "true".to_owned()),
            ("order", "clickcount".to_owned()),
            ("reverse", "true".to_owned()),
            ("limit", search.limit.clamp(1, 100).to_string()),
        ];
        if let Some(name) = search.name.map(str::trim).filter(|n| !n.is_empty()) {
            query.push(("name", name.to_owned()));
        }
        if let Some(code) = search.country_code.map(str::trim).filter(|c| !c.is_empty()) {
            query.push(("countrycode", code.to_uppercase()));
        }
        if let Some(tag) = search.tag.map(str::trim).filter(|t| !t.is_empty()) {
            query.push(("tag", tag.to_lowercase()));
        }
        let stations: Vec<Station> = self.get("stations/search", &query, timeout).await?;
        Ok(stations.into_iter().filter(|s| is_playable(s.stream_url())).collect())
    }

    pub async fn by_uuid(&self, uuid: &str) -> Result<Option<Station>> {
        if !looks_like_uuid(uuid) {
            return Ok(None);
        }
        let stations: Vec<Station> =
            self.get(&format!("stations/byuuid/{uuid}"), &[], Duration::from_secs(8)).await?;
        Ok(stations.into_iter().find(|s| is_playable(s.stream_url())))
    }

    /// Tells the directory a station was played. It ranks stations by this, and asks apps to send it.
    pub async fn count_click(&self, uuid: &str) {
        if !looks_like_uuid(uuid) {
            return;
        }
        let result: Result<serde_json::Value> = self.get(&format!("url/{uuid}"), &[], Duration::from_secs(8)).await;
        if let Err(error) = result {
            tracing::debug!(%error, "could not count the station click");
        }
    }
}

/// Only plain web streams are handed to the player.
pub fn is_playable(url: &str) -> bool {
    matches!(reqwest::Url::parse(url), Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
}

pub fn looks_like_uuid(text: &str) -> bool {
    text.len() == 36
        && text.chars().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "uses the network"]
    async fn live_directory_search_and_lookup() {
        let radio = RadioBrowser::new(reqwest::Client::builder().user_agent("zwifty-bot-test").build().unwrap());
        let timeout = Duration::from_secs(10);

        let by_name = radio.search(Search { name: Some("bbc world service"), limit: 5, ..Default::default() }, timeout).await.unwrap();
        assert!(!by_name.is_empty());
        println!("by name: {} · {}", by_name[0].display_name(), by_name[0].summary());

        let bangladesh = radio.search(Search { country_code: Some("bd"), limit: 10, ..Default::default() }, timeout).await.unwrap();
        assert!(!bangladesh.is_empty());
        assert!(bangladesh.iter().all(|s| s.countrycode.eq_ignore_ascii_case("BD")));
        println!("Bangladesh: {:?}", bangladesh.iter().map(Station::display_name).collect::<Vec<_>>());

        let jazz = radio.search(Search { tag: Some("Jazz"), limit: 3, ..Default::default() }, timeout).await.unwrap();
        assert!(!jazz.is_empty());

        let again = radio.by_uuid(&by_name[0].stationuuid).await.unwrap().expect("found by its ID");
        assert_eq!(again.stationuuid, by_name[0].stationuuid);
        assert_eq!(radio.by_uuid("00000000-0000-0000-0000-000000000000").await.unwrap().map(|s| s.name), None);
    }

    fn station(json: &str) -> Station {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn reads_a_station_and_prefers_the_resolved_address() {
        let s = station(
            r#"{"stationuuid":"598c4d0e-6b06-43fb-bff4-717c591213a9","name":" BBC World Service ",
                "url":"https://example.org/list.m3u","url_resolved":"https://example.org/stream",
                "tags":"news, talk,,world,extra","countrycode":"gb","codec":"MP3","bitrate":56,
                "geo_lat":null,"votes":95}"#,
        );
        assert_eq!(s.stream_url(), "https://example.org/stream");
        assert_eq!(s.display_name(), "BBC World Service");
        assert_eq!(s.summary(), "GB · MP3 56 kbps · news, talk, world");
    }

    #[test]
    fn copes_with_missing_fields() {
        let s = station(r#"{"stationuuid":"x","name":"","url":"http://example.org/a"}"#);
        assert_eq!(s.stream_url(), "http://example.org/a");
        assert_eq!(s.display_name(), "Unnamed station");
        assert_eq!(s.summary(), "");
    }

    #[test]
    fn only_web_addresses_are_playable() {
        assert!(is_playable("https://example.org/stream.mp3"));
        assert!(is_playable("http://10.0.0.1:8000/live"));
        assert!(!is_playable("file:///etc/passwd"));
        assert!(!is_playable("concat:a|b"));
        assert!(!is_playable("rtmp://example.org/live"));
        assert!(!is_playable(""));
    }

    #[test]
    fn tells_a_station_id_from_typed_text() {
        assert!(looks_like_uuid("598c4d0e-6b06-43fb-bff4-717c591213a9"));
        assert!(!looks_like_uuid("bbc world service"));
        assert!(!looks_like_uuid("598c4d0e-6b06-43fb-bff4-717c591213a"));
        assert!(!looks_like_uuid("598c4d0e/6b06-43fb-bff4-717c591213a9"));
    }
}
