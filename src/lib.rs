#![doc = include_str!("../README.md")]

mod snapshot;

use std::{fmt, time::Duration};

use chrono::{SecondsFormat, Utc};
use reqwest::{Url, header::HeaderValue, redirect, retry};
use serde_json::{Value, json};
pub use snapshot::{Item, List, Snapshot};
use snapshot::{Page, Pending};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("{0}")]
    Login(&'static str),
    #[error("API returned HTTP {0}")]
    Api(u16),
    #[error("HTTP request failed")]
    Http,
    #[error("Invalid Keep request or response")]
    Protocol,
}

pub struct MasterToken(String);

impl MasterToken {
    pub fn new(token: String) -> Self {
        Self(token)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for MasterToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterToken([redacted])")
    }
}

pub struct Client {
    http: reqwest::Client,
    auth_url: Url,
    changes_url: Url,
    email: String,
    master_token: MasterToken,
    device_id: String,
    authorization: Option<HeaderValue>,
    session: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

impl Client {
    pub fn new(email: &str, master_token: &str, device_id: &str) -> Result<Self, Error> {
        if [email, master_token, device_id]
            .iter()
            .any(|s| s.trim().is_empty() || s.contains(char::is_control))
        {
            return Err(Error::Login("InvalidCredentials"));
        }
        let http = reqwest::Client::builder()
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| Error::Http)?;
        Ok(Self {
            http,
            auth_url: Url::parse("https://android.clients.google.com/auth")
                .map_err(|_| Error::Protocol)?,
            changes_url: Url::parse("https://www.googleapis.com/notes/v1/changes")
                .map_err(|_| Error::Protocol)?,
            email: email.into(),
            master_token: MasterToken::new(master_token.into()),
            device_id: device_id.into(),
            authorization: None,
            session: format!(
                "s--{}--{}",
                Utc::now().timestamp_millis(),
                rand::random_range(1_000_000_000u64..10_000_000_000)
            ),
        })
    }

    /// For integration tests only. Supply both full loopback URLs and use fake credentials.
    pub fn with_endpoints(mut self, auth: &str, changes: &str) -> Result<Self, Error> {
        fn local(endpoint: &str) -> Result<Url, Error> {
            let url = Url::parse(endpoint).map_err(|_| Error::Protocol)?;
            match url.host_str() {
                Some("127.0.0.1" | "[::1]" | "localhost") => Ok(url),
                _ => Err(Error::Protocol),
            }
        }
        self.auth_url = local(auth)?;
        self.changes_url = local(changes)?;
        self.authorization = None;
        Ok(self)
    }

    async fn refresh(&self) -> Result<HeaderValue, Error> {
        let response = self.http.post(self.auth_url.clone())
            .header("User-Agent", "GoogleAuth/1.4")
            .header("Accept-Encoding", "identity")
            .form(&[
                ("accountType", "HOSTED_OR_GOOGLE"),
                ("Email", self.email.as_str()),
                ("has_permission", "1"),
                ("EncryptedPasswd", self.master_token.as_str()),
                ("service", "oauth2:https://www.googleapis.com/auth/memento https://www.googleapis.com/auth/reminders"),
                ("source", "android"),
                ("androidId", self.device_id.as_str()),
                ("app", "com.google.android.keep"),
                ("client_sig", "38918a453d07199354f8b19af05ec6562ced5788"),
                ("device_country", "us"),
                ("operatorCountry", "us"),
                ("lang", "en"),
                ("sdk_version", "17"),
                ("google_play_services_version", "240913000"),
            ])
            .send().await.map_err(|_| Error::Http)?;
        let status = response.status();
        if !status.is_success() && !matches!(status.as_u16(), 400 | 401 | 403) {
            return Err(Error::Api(status.as_u16()));
        }
        let body = response.bytes().await.map_err(|_| Error::Http)?;
        let body = std::str::from_utf8(&body).map_err(|_| Error::Protocol)?;
        let field = |prefix: &str| body.lines().find_map(|line| line.strip_prefix(prefix));
        if let Some(code) = field("Error=") {
            // Never reflect arbitrary server text, even if it looks like an identifier.
            let safe = [
                "BadAuthentication",
                "NeedsBrowser",
                "CaptchaRequired",
                "AccountDeleted",
                "AccountDisabled",
                "ServiceDisabled",
                "ServiceUnavailable",
                "InvalidSecondFactor",
            ]
            .into_iter()
            .find(|known| *known == code)
            .unwrap_or("LoginFailed");
            return Err(Error::Login(safe));
        }
        if !status.is_success() {
            return Err(Error::Api(status.as_u16()));
        }
        let token = field("Auth=")
            .filter(|s| !s.is_empty())
            .ok_or(Error::Login("LoginFailed"))?;
        let mut auth =
            HeaderValue::from_str(&format!("OAuth {token}")).map_err(|_| Error::Protocol)?;
        auth.set_sensitive(true);
        Ok(auth)
    }

    async fn changes(&mut self, version: Option<&str>, nodes: Vec<Value>) -> Result<Page, Error> {
        let capabilities = [
            "NC", "PI", "LB", "AN", "SH", "DR", "TR", "IN", "SNB", "MI", "CO",
        ];
        let mut body = json!({
            "nodes": nodes,
            "clientTimestamp": timestamp(),
            "requestHeader": {
                "clientSessionId": self.session,
                "clientPlatform": "ANDROID",
                "clientVersion": {"major":"9","minor":"9","build":"9","revision":"9"},
                "capabilities": capabilities.map(|kind| json!({"type": kind}))
            }
        });
        if let Some(version) = version {
            body["targetVersion"] = json!(version);
        }
        let mut retried = false;
        loop {
            let auth = match &self.authorization {
                Some(auth) => auth,
                None => self.authorization.insert(self.refresh().await?),
            };
            let response = self
                .http
                .post(self.changes_url.clone())
                .header("Authorization", auth)
                .json(&body)
                .send()
                .await
                .map_err(|_| Error::Http)?;
            let result = if response.status().is_success() {
                Page::decode(&response.bytes().await.map_err(|_| Error::Http)?)
            } else {
                Err(Error::Api(response.status().as_u16()))
            };
            if !matches!(result, Err(Error::Api(401))) {
                return result;
            }
            self.authorization = None;
            if retried {
                return result;
            }
            retried = true;
        }
    }

    /// Start a new full read, following every page before exposing any lists.
    pub async fn fetch(&mut self) -> Result<Snapshot, Error> {
        let mut pending = Pending::default();
        let mut version = None;
        let mut versions = std::collections::HashSet::new();
        loop {
            let page = self.changes(version.as_deref(), vec![]).await?;
            pending.apply(page.nodes);
            if !page.truncated {
                return Ok(pending.finish(page.to_version));
            }
            if !versions.insert(page.to_version.clone()) {
                return Err(Error::Protocol);
            }
            version = Some(page.to_version);
        }
    }

    /// Submit one batch from an active list. Success is not confirmation of deletion.
    /// Fetch again to verify what Keep applied.
    pub async fn delete_items(
        &mut self,
        snapshot: &Snapshot,
        list_id: &str,
        ids: &[&str],
    ) -> Result<(), Error> {
        let nodes = snapshot.deletions(list_id, ids)?;
        if !nodes.is_empty() {
            self.changes(Some(&snapshot.version), nodes).await?;
        }
        Ok(())
    }
}
