#![doc = include_str!("../README.md")]

mod snapshot;

use std::{fmt, time::Duration};

use chrono::{SecondsFormat, Utc};
use reqwest::{Url, header::HeaderValue, redirect, retry};
use serde_json::{Value, json};
use snapshot::{Edit, Page, Pending};
pub use snapshot::{Item, List, Snapshot};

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

const AUTH_URL: &str = "https://android.clients.google.com/auth";
const CLIENT_SIGNATURE: &str = "38918a453d07199354f8b19af05ec6562ced5788";

fn http_client() -> Result<reqwest::Client, Error> {
    reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| Error::Http)
}

fn check_credentials(credentials: [&str; 3]) -> Result<(), Error> {
    if credentials
        .iter()
        .any(|s| s.trim().is_empty() || s.contains(char::is_control))
    {
        return Err(Error::Login("InvalidCredentials"));
    }
    Ok(())
}

/// Post an Android sign-in form and return the value of the `wanted` response field.
async fn sign_in(
    http: &reqwest::Client,
    url: Url,
    email: &str,
    device_id: &str,
    fields: &[(&str, &str)],
    wanted: &str,
) -> Result<String, Error> {
    let mut form = vec![
        ("accountType", "HOSTED_OR_GOOGLE"),
        ("Email", email),
        ("has_permission", "1"),
        ("source", "android"),
        ("androidId", device_id),
        ("client_sig", CLIENT_SIGNATURE),
        ("device_country", "us"),
        ("operatorCountry", "us"),
        ("lang", "en"),
        ("sdk_version", "17"),
        ("google_play_services_version", "240913000"),
    ];
    form.extend_from_slice(fields);
    let response = http
        .post(url)
        .header("User-Agent", "GoogleAuth/1.4")
        .header("Accept-Encoding", "identity")
        .form(&form)
        .send()
        .await
        .map_err(|_| Error::Http)?;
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
    field(wanted)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or(Error::Login("LoginFailed"))
}

/// Trade the `oauth_token` cookie from Google's embedded sign-in page for a master token.
/// The cookie expires within minutes. Use the same `device_id` with [`Client::new`].
pub async fn exchange_token(
    email: &str,
    oauth_cookie: &str,
    device_id: &str,
) -> Result<MasterToken, Error> {
    let url = Url::parse(AUTH_URL).map_err(|_| Error::Protocol)?;
    exchange_token_at(url, email, oauth_cookie, device_id).await
}

async fn exchange_token_at(
    url: Url,
    email: &str,
    oauth_cookie: &str,
    device_id: &str,
) -> Result<MasterToken, Error> {
    check_credentials([email, oauth_cookie, device_id])?;
    let fields = [
        ("add_account", "1"),
        ("ACCESS_TOKEN", "1"),
        ("Token", oauth_cookie),
        ("service", "ac2dm"),
        ("callerSig", CLIENT_SIGNATURE),
        ("droidguard_results", "dummy123"),
    ];
    sign_in(&http_client()?, url, email, device_id, &fields, "Token=")
        .await
        .map(MasterToken)
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

impl Client {
    pub fn new(email: &str, master_token: &str, device_id: &str) -> Result<Self, Error> {
        check_credentials([email, master_token, device_id])?;
        Ok(Self {
            http: http_client()?,
            auth_url: Url::parse(AUTH_URL).map_err(|_| Error::Protocol)?,
            changes_url: Url::parse("https://www.googleapis.com/notes/v1/changes")
                .map_err(|_| Error::Protocol)?,
            email: email.into(),
            master_token: MasterToken(master_token.into()),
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
        let fields = [
            ("EncryptedPasswd", self.master_token.as_str()),
            (
                "service",
                "oauth2:https://www.googleapis.com/auth/memento https://www.googleapis.com/auth/reminders",
            ),
            ("app", "com.google.android.keep"),
        ];
        let token = sign_in(
            &self.http,
            self.auth_url.clone(),
            &self.email,
            &self.device_id,
            &fields,
            "Auth=",
        )
        .await?;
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
            pending.apply(page.nodes, &self.email);
            if page.truncated != Some(true) {
                return Ok(pending.finish(self.email.clone(), page.to_version));
            }
            if !versions.insert(page.to_version.clone()) {
                return Err(Error::Protocol);
            }
            version = Some(page.to_version);
        }
    }

    /// Submit one batch from an active list in a snapshot of this account. Success is not confirmation of deletion.
    /// Fetch again to verify what Keep applied.
    pub async fn delete_items(
        &mut self,
        snapshot: &Snapshot,
        list_id: &str,
        ids: &[&str],
    ) -> Result<(), Error> {
        self.submit(snapshot, list_id, ids.iter().map(|&id| (id, Edit::Delete)))
            .await
    }

    /// Submit checks and unchecks for a single list. The first edit for each ID wins.
    /// Leaves out the text, so a rename made since the snapshot survives. Other fields can
    /// still be stale, so fetch right before calling. Fetch again to confirm what Keep applied:
    /// it ignores a check on an item while one indented under it stays unchecked, and
    /// unchecking an indented item also unchecks its parent.
    pub async fn set_checked(
        &mut self,
        snapshot: &Snapshot,
        list_id: &str,
        items: &[(&str, bool)],
    ) -> Result<(), Error> {
        let edits = items
            .iter()
            .map(|&(id, checked)| (id, Edit::Check(checked)));
        self.submit(snapshot, list_id, edits).await
    }

    async fn submit<'a>(
        &mut self,
        snapshot: &Snapshot,
        list_id: &str,
        edits: impl Iterator<Item = (&'a str, Edit)>,
    ) -> Result<(), Error> {
        // Uploading another account's items would disclose them.
        if snapshot.email != self.email {
            return Err(Error::Protocol);
        }
        let nodes = snapshot.edits(list_id, edits)?;
        if !nodes.is_empty() {
            self.changes(Some(&snapshot.version), nodes).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    use super::*;

    async fn exchange(status: u16, body: &str) -> (Result<MasterToken, Error>, MockServer) {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
        let url = Url::parse(&server.uri()).unwrap();
        let result = exchange_token_at(url, "me@example.com", "private-cookie", "device").await;
        (result, server)
    }

    #[tokio::test]
    async fn exchanges_the_sign_in_cookie_for_a_master_token() {
        let (token, server) = exchange(200, "Email=me@example.com\nToken=private-master\n").await;
        let token = token.unwrap();
        assert_eq!(token.as_str(), "private-master");
        assert!(!format!("{token:?}").contains("private"));

        let sent = server.received_requests().await.unwrap().remove(0);
        let form: BTreeMap<String, String> = Url::parse(&format!(
            "http://form/?{}",
            String::from_utf8(sent.body).unwrap()
        ))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
        let expected = [
            ("ACCESS_TOKEN", "1"),
            ("Email", "me@example.com"),
            ("Token", "private-cookie"),
            ("accountType", "HOSTED_OR_GOOGLE"),
            ("add_account", "1"),
            ("androidId", "device"),
            ("callerSig", CLIENT_SIGNATURE),
            ("client_sig", CLIENT_SIGNATURE),
            ("device_country", "us"),
            ("droidguard_results", "dummy123"),
            ("google_play_services_version", "240913000"),
            ("has_permission", "1"),
            ("lang", "en"),
            ("operatorCountry", "us"),
            ("sdk_version", "17"),
            ("service", "ac2dm"),
            ("source", "android"),
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned()));
        assert_eq!(form, BTreeMap::from(expected));
    }

    #[tokio::test]
    async fn rejects_a_bad_cookie_or_a_reply_without_a_token() {
        let (rejected, _server) = exchange(403, "Error=BadAuthentication\nInfo=private").await;
        assert_eq!(rejected.unwrap_err(), Error::Login("BadAuthentication"));
        let (missing, _server) = exchange(200, "Auth=private-other").await;
        assert_eq!(missing.unwrap_err(), Error::Login("LoginFailed"));
    }
}
