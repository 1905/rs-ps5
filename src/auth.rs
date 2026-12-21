use crate::{Store, atomic, platform, try_lock};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Duration, Utc};
use reqwest::{
    blocking::Client,
    header::{AUTHORIZATION, COOKIE, LOCATION},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    time::Instant,
};
use url::Url;

const CLIENT: &str = "09515159-7237-4370-9b40-3806e67c0891";
const BASIC: &str =
    "Basic MDk1MTUxNTktNzIzNy00MzcwLTliNDAtMzgwNmU2N2MwODkxOnVjUGprYTV0bnRCMktxc1A=";
const REDIRECT: &str = "com.scee.psxandroid.scecompcall://redirect";
const SCOPES: &str = "psn:mobile.v2.core psn:clientapp";
const OAUTH: &str = "https://ca.account.sony.com/api/authz/v3/oauth";

#[derive(thiserror::Error, Debug)]
#[error("Not signed in. Sign in with the PS5 Captures app.")]
pub struct SignedOut;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    version: u32,
    access_token: String,
    refresh_token: String,
    #[serde(serialize_with = "crate::iso_seconds")]
    pub expires_at: DateTime<Utc>,
    #[serde(serialize_with = "crate::iso_seconds")]
    pub refresh_expires_at: DateTime<Utc>,
}

impl Session {
    pub fn active(&self) -> bool {
        self.refresh_expires_at > Utc::now()
    }
    fn from_exchange(data: &Value, previous: Option<&Self>) -> Result<Self> {
        let now = Utc::now();
        let expiry =
            |value: &Value| now.checked_add_signed(Duration::try_seconds(value.as_i64()?)?);
        let access = data["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Missing PSN access token")?;
        let refresh = data["refresh_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| previous.map(|p| p.refresh_token.as_str()))
            .context("Missing PSN refresh token")?;
        let expires_at = expiry(&data["expires_in"]).context("Invalid PSN access expiry")?;
        let refresh_expires_at = expiry(&data["refresh_token_expires_in"])
            .or_else(|| {
                previous
                    .filter(|p| p.refresh_token == refresh)
                    .map(|p| p.refresh_expires_at)
            })
            .unwrap_or(now + Duration::days(60));
        Ok(Self {
            version: 1,
            access_token: access.into(),
            refresh_token: refresh.into(),
            expires_at,
            refresh_expires_at,
        })
    }
    fn legacy(bytes: &[u8]) -> Result<Self> {
        // Swift's default JSONEncoder uses seconds since 2001-01-01.
        let mut data: Value = serde_json::from_slice(bytes)?;
        data["version"] = 1.into();
        for field in ["expiresAt", "refreshExpiresAt"] {
            let when = data[field].as_f64().context("Malformed Keychain date")? + 978307200.;
            data[field] = serde_json::to_value(
                DateTime::from_timestamp_millis((when * 1000.) as i64)
                    .context("Invalid Keychain date")?,
            )?;
        }
        Ok(serde_json::from_value(data)?)
    }
}

impl Store {
    fn auth_lock(&self) -> Result<crate::LockGuard> {
        let start = Instant::now();
        loop {
            if let Some(lock) = try_lock(&self.root.join(".auth.lock"))? {
                return Ok(lock);
            }
            ensure!(
                start.elapsed().as_secs() < 120,
                "Timed out waiting for the shared sign-in"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    fn mark_migrated(&self) -> Result<()> {
        atomic(
            &self.root.join(".keychain-migrated"),
            b"Session stored in auth.json\n",
        )
    }
    fn read_locked(&self) -> Result<Option<Session>> {
        let path = self.root.join("auth.json");
        let mut file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("Cannot open auth.json"),
        };
        let meta = file.metadata()?;
        // SAFETY: geteuid has no preconditions.
        ensure!(
            meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.nlink() == 1,
            "Refusing foreign or linked auth.json"
        );
        if meta.mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        let mut bytes = vec![];
        file.read_to_end(&mut bytes)?;
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(version) = value["version"].as_u64() {
                ensure!(version == 1, "Unsupported auth.json version {version}");
            }
            if let Ok(t) = serde_json::from_value::<Session>(value)
                && !t.refresh_token.is_empty()
                && !t.access_token.is_empty()
            {
                return Ok(Some(t));
            }
        }
        let backup = format!("auth.json.corrupt-{}", Utc::now().format("%s%f"));
        self.mark_migrated()?;
        fs::rename(path, self.root.join(&backup))?;
        bail!("Damaged sign-in file moved to {backup}. Sign in again.")
    }
    fn write_locked(&self, t: &Session) -> Result<()> {
        self.mark_migrated()?;
        atomic(&self.root.join("auth.json"), &serde_json::to_vec_pretty(t)?)
    }
    fn clear_locked(&self) -> Result<()> {
        self.mark_migrated()?;
        match fs::remove_file(self.root.join("auth.json")) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
    pub fn sign_out(&self) -> Result<()> {
        let _lock = self.auth_lock()?;
        // A damaged file was moved aside under this same lock. Refuse to
        // discard foreign or newer files, which are still present.
        if let Err(e) = self.read_locked()
            && self.root.join("auth.json").try_exists()?
        {
            return Err(e);
        }
        self.clear_locked()
    }
    pub fn session(&self, interactive: bool) -> Result<Option<Session>> {
        let _lock = self.auth_lock()?;
        let current = self.read_locked()?;
        if current.is_some() || self.root.join(".keychain-migrated").try_exists()? {
            return Ok(current);
        }
        // Test and alternate libraries must never import the user's real credentials.
        if self.root != crate::home()?.join("Library/Application Support/PS5Captures") {
            return Ok(None);
        }
        if let Some(bytes) = platform::legacy_session(interactive)? {
            let session = Session::legacy(&bytes)?;
            self.write_locked(&session)?;
            Ok(Some(session))
        } else {
            self.mark_migrated()?;
            Ok(None)
        }
    }
    pub fn sign_in(&self, cookie: &str) -> Result<()> {
        let client = crate::gallery::client()?;
        let response = client
            .get(format!("{OAUTH}/authorize"))
            .query(&[
                ("access_type", "offline"),
                ("client_id", CLIENT),
                ("redirect_uri", REDIRECT),
                ("response_type", "code"),
                ("scope", SCOPES),
                ("npsso", ""),
            ])
            .header(COOKIE, format!("npsso={cookie}"))
            .send()
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            response.status() == 302,
            "Sign-in returned HTTP {}",
            response.status()
        );
        let location = response
            .headers()
            .get(LOCATION)
            .context("Missing PSN redirect")?
            .to_str()?;
        let url = Url::parse(location)?;
        let code = url
            .query_pairs()
            .find(|(k, _)| k == "code")
            .with_context(|| {
                let desc = url
                    .query_pairs()
                    .find(|(k, _)| k == "error_description")
                    .map(|(_, v)| v.chars().take(180).collect::<String>())
                    .unwrap_or_else(|| "Please try again.".into());
                format!("Sign-in rejected. {desc}")
            })?
            .1;
        let session = exchange(
            &client,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", REDIRECT),
            ],
            None,
        )?;
        let _lock = self.auth_lock()?;
        self.read_locked()?;
        self.write_locked(&session)
    }
    pub(crate) fn access(&self, client: &Client, rejected: Option<&str>) -> Result<String> {
        let _lock = self.auth_lock()?;
        let t = self.read_locked()?.ok_or(SignedOut)?;
        if !t.active() {
            self.clear_locked()?;
            return Err(SignedOut.into());
        }
        if t.expires_at > Utc::now() + Duration::minutes(10) && rejected != Some(&t.access_token) {
            return Ok(t.access_token);
        }
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", &t.refresh_token),
            ("token_format", "jwt"),
            ("scope", SCOPES),
        ];
        match exchange(client, &form, Some(&t)) {
            Ok(new) => {
                self.write_locked(&new)?;
                Ok(new.access_token)
            }
            Err(e) => {
                if e.is::<SignedOut>() {
                    self.clear_locked()?;
                }
                Err(e)
            }
        }
    }
}

fn exchange(client: &Client, form: &[(&str, &str)], previous: Option<&Session>) -> Result<Session> {
    let resp = client
        .post(format!("{OAUTH}/token"))
        .header(AUTHORIZATION, BASIC)
        .form(form)
        .send()
        .map_err(reqwest::Error::without_url)?;
    if previous.is_some() && matches!(resp.status().as_u16(), 400 | 401) {
        return Err(SignedOut.into());
    }
    ensure!(
        resp.status().is_success(),
        "PSN token exchange returned HTTP {}",
        resp.status()
    );
    Session::from_exchange(&resp.json()?, previous)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn refresh_retains_known_expiry_and_token() {
        let t = Session::from_exchange(&json!({"access_token":"a","refresh_token":"r","expires_in":300,"refresh_token_expires_in":800}),None).unwrap();
        let new = Session::from_exchange(&json!({"access_token":"b","expires_in":300}), Some(&t))
            .unwrap();
        assert_eq!(t.refresh_expires_at, new.refresh_expires_at);
        assert_eq!(new.refresh_token, "r");
        let disk = serde_json::to_value(new).unwrap();
        for field in ["expiresAt", "refreshExpiresAt"] {
            assert_eq!(disk[field].as_str().unwrap().len(), 20);
        }
    }
    #[test]
    fn migration_epoch_permissions_and_logout() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().into()).unwrap();
        let session = Session::legacy(
            br#"{"accessToken":"a","refreshToken":"b","expiresAt":0,"refreshExpiresAt":100}"#,
        )
        .unwrap();
        assert_eq!(session.expires_at.timestamp(), 978307200);
        store.write_locked(&session).unwrap();
        let path = store.root.join("auth.json");
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        store.sign_out().unwrap();
        assert!(!path.exists());
        assert!(store.root.join(".keychain-migrated").exists());
    }
}
