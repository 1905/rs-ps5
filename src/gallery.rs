use crate::{
    SignedOut, Store, media,
    store::{id, is_video},
};
use anyhow::{Context, Result, ensure};
use reqwest::{
    blocking::Client,
    header::{COOKIE, HeaderMap, RANGE, SET_COOKIE},
    redirect::Policy,
};
use serde_json::Value;
use std::{
    io::{Read, Write},
    path::PathBuf,
    time::Duration,
};
use url::Url;

const GALLERY: &str = "https://m.np.playstation.com/api/gameMediaService/v2/c2s/category/cloudMediaGallery/ugcType/all";
const KEYS: [&str; 3] = ["Key-Pair-Id", "Signature", "Policy"];

pub(crate) fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent(concat!("PS5Captures/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(90))
        .redirect(Policy::none())
        .build()?)
}

#[derive(Clone, Default)]
struct Cookies(Vec<(&'static str, String)>);
impl Cookies {
    fn parse(headers: &HeaderMap) -> Self {
        let mut pairs = Vec::new();
        for key in KEYS {
            let prefix = format!("CloudFront-{key}=");
            let value = headers
                .get_all(SET_COOKIE)
                .iter()
                .filter_map(|s| s.to_str().ok())
                .flat_map(|s| s.split(','))
                .find_map(|s| s.trim().strip_prefix(&prefix)?.split(';').next());
            let Some(v) = value else {
                return Self::default();
            };
            pairs.push((key, v.to_owned()));
        }
        Self(pairs)
    }
    fn sign(&self, raw: &Url) -> Url {
        let mut url = raw.clone();
        if self.0.is_empty() {
            return url;
        }
        // A CDN URL may already contain percent-encoded data, literal '+' or
        // an existing signature. Retain the unrelated bytes exactly as sent.
        let mut query = raw
            .query()
            .unwrap_or_default()
            .split('&')
            .filter(|s| !s.is_empty() && !KEYS.contains(&s.split('=').next().unwrap()))
            .collect::<Vec<_>>()
            .join("&");
        for (key, value) in &self.0 {
            if !query.is_empty() {
                query.push('&');
            }
            query.push_str(key);
            query.push('=');
            for b in value.bytes() {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                    query.push(char::from(b))
                } else {
                    query.push_str(&format!("%{b:02X}"))
                }
            }
        }
        url.set_query(Some(&query));
        url
    }
    fn fetch(&self, client: &Client, url: &Url, range: Option<&str>) -> Result<Vec<u8>> {
        ensure!(
            url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
            "Expected an HTTPS media URL"
        );
        let mut request = client.get(self.sign(url));
        if !self.0.is_empty() {
            request = request.header(
                COOKIE,
                self.0
                    .iter()
                    .map(|(k, v)| format!("CloudFront-{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("; "),
            );
        }
        if let Some(range) = range {
            request = request.header(RANGE, range);
        }
        let response = request.send().map_err(reqwest::Error::without_url)?;
        let status = response.status();
        if status.as_u16() == 403 {
            return Err(Forbidden.into());
        }
        ensure!(status.is_success(), "Media server returned HTTP {status}");
        ensure!(
            range.is_none() || status.as_u16() == 206,
            "Media server ignored the requested byte range"
        );
        let mut bytes = Vec::new();
        response
            .take(128 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .context("Failed to read media")?;
        ensure!(
            !bytes.is_empty() && bytes.len() <= 128 * 1024 * 1024,
            "Empty or oversized media response"
        );
        Ok(bytes)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Media authorization expired (HTTP 403)")]
pub(crate) struct Forbidden;

#[derive(Default)]
pub(crate) struct Page {
    pub items: Vec<Value>,
    pub next: Option<String>,
    cookies: Cookies,
}

pub(crate) trait Gallery {
    fn page(&self, cursor: Option<&str>) -> Result<Page>;
    fn download(&self, page: &Page, item: &Value) -> Result<PathBuf>;
}

pub(crate) struct Psn<'a> {
    pub store: &'a Store,
    pub http: Client,
}

impl Gallery for Psn<'_> {
    fn page(&self, cursor: Option<&str>) -> Result<Page> {
        self.store.check_cancelled()?;
        let mut token = self.store.access(&self.http, None)?;
        for attempt in 0..2 {
            let mut request = self
                .http
                .get(GALLERY)
                .query(&[("limit", "100")])
                .bearer_auth(&token);
            if let Some(cursor) = cursor {
                request = request.query(&[("cursorMark", cursor)])
            }
            let response = request.send().map_err(reqwest::Error::without_url)?;
            if response.status().as_u16() == 401 {
                if attempt == 1 {
                    return Err(SignedOut.into());
                }
                token = self.store.access(&self.http, Some(&token))?;
                continue;
            }
            ensure!(
                response.status().is_success(),
                "Gallery returned HTTP {}",
                response.status()
            );
            let cookies = Cookies::parse(response.headers());
            let mut body: Value = response.json()?;
            let items = body["ugcDocument"]
                .as_array_mut()
                .context("Malformed PSN gallery")?;
            items.retain(|i| id(i).is_some());
            let items = std::mem::take(items);
            let next = body["nextCursorMark"].as_str().map(str::to_owned);
            return Ok(Page {
                items,
                next,
                cookies,
            });
        }
        unreachable!()
    }
    fn download(&self, page: &Page, item: &Value) -> Result<PathBuf> {
        self.store.check_cancelled()?;
        let video = is_video(item);
        let raw = if video {
            item["videoUrl"].as_str()
        } else {
            item["screenshotUrl"]
                .as_str()
                .or_else(|| item["largePreviewImage"].as_str())
        };
        let url = raw
            .and_then(|s| Url::parse(s).ok())
            .ok_or_else(|| media::Permanent("Missing media URL".into()))?;
        let ext = if video {
            "mp4"
        } else if url.path().to_ascii_lowercase().ends_with(".png") {
            "png"
        } else {
            "jpg"
        };
        let name = file_name(item, ext)?;
        let mut dest = self.store.media.join(&name);
        // A previous run may have published the file just before it stopped,
        // or a user may already own the name. Never overwrite either copy.
        let mut suffix = 1;
        while dest.symlink_metadata().is_ok()
            || (video
                && [
                    "ts",
                    "discontinuous.ts",
                    "fragmented.mp4",
                    "discontinuous.mp4",
                ]
                .iter()
                .any(|e| dest.with_extension(e).symlink_metadata().is_ok()))
        {
            suffix += 1;
            dest = self.store.media.join(format!("{suffix}-{name}"));
        }
        if video {
            return media::download_hls(&url, &dest, |part, range| {
                self.store.check_cancelled()?;
                ensure!(
                    part.origin() == url.origin(),
                    "Unexpected media host in playlist"
                );
                page.cookies.fetch(&self.http, part, range)
            });
        }
        let data = page.cookies.fetch(&self.http, &url, None)?;
        let mut temp = tempfile::Builder::new()
            .prefix(".screenshot.download-")
            .suffix(".part")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666))
            .tempfile_in(&self.store.media)?;
        temp.write_all(&data)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&dest)?;
        Ok(dest)
    }
}

fn file_name(item: &Value, ext: &str) -> Result<String> {
    let key = id(item).context("Invalid media ID")?;
    let date = item["uploadDate"]
        .as_str()
        .and_then(|s| s.get(..10))
        .filter(|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok());
    let game = item["sceTitleName"]
        .as_str()
        .unwrap_or("")
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    let mut game = game.chars().take(60).collect::<String>();
    ensure!(key.len() <= 210, "Media ID too long");
    while !game.is_empty() && game.len() + key.len() > 210 {
        game.pop();
    }
    let parts = [date, (!game.is_empty()).then_some(&game), Some(key)];
    Ok(format!(
        "{}.{}",
        parts.into_iter().flatten().collect::<Vec<_>>().join("_"),
        ext
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signs_once_and_retains_query() {
        let mut h = HeaderMap::new();
        h.append(
            SET_COOKIE,
            "CloudFront-Key-Pair-Id=one; Path=/, CloudFront-Policy=a=b; Path=/"
                .parse()
                .unwrap(),
        );
        h.append(
            SET_COOKIE,
            "CloudFront-Signature=tw~o; Secure".parse().unwrap(),
        );
        let c = Cookies::parse(&h);
        let url = c.sign(&Url::parse("https://example.test/a?x=a%2Bb+%20~&Policy=old").unwrap());
        assert_eq!(c.sign(&url), url);
        assert_eq!(url.query_pairs().count(), 4);
        assert!(url.as_str().contains("x=a%2Bb+%20~"));
        assert!(url.as_str().contains("Signature=tw~o"));
        assert!(url.as_str().contains("Policy=a%3Db"));
    }
    #[test]
    fn no_path_injection() {
        assert!(file_name(&serde_json::json!({"id":"../foo"}), "jpg").is_err());
        assert_eq!(file_name(&serde_json::json!({"id":"x","sceTitleName":"世界:  A","uploadDate":"2024-01-03T11:00:00Z"}),"png").unwrap(),"2024-01-03_世界_A_x.png");
    }
}
