use crate::cache::Cache;
use crate::result::{Component, Failure, Missing, Result, present};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use reqwest::{Client, Method, Response, StatusCode, Url, header};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

const TOKEN_PATH: &str = "/personalapitoken-service/personal-api/personal-api-key/token";
const JSON_LIMIT: usize = 2 * 1024 * 1024;

struct Token {
    value: Arc<str>,
    expiration: i64,
}

pub struct Garmin {
    base: Url,
    key: String,
    http: Client,
    token: Mutex<Option<Token>>,
    cache: Arc<Cache>,
}

impl Garmin {
    pub fn new(base: &str, key: String, cache: Cache) -> Result<Self> {
        let base = Url::parse(base).map_err(|_| Failure::invalid("Invalid Garmin base URL."))?;
        let valid_host = match base.host() {
            Some(url::Host::Ipv4(addr)) => addr.is_loopback(),
            Some(url::Host::Ipv6(addr)) => addr.is_loopback(),
            Some(url::Host::Domain("localhost")) => true,
            Some(url::Host::Domain(
                "personal.connectapi.garmin.com" | "personal.connectapi.garmin.cn",
            )) => base.scheme() == "https" && base.port().is_none(),
            _ => false,
        };
        if !valid_host
            || !matches!(base.scheme(), "http" | "https")
            || !base.username().is_empty()
            || base.password().is_some()
            || base.path() != "/"
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Failure::invalid(
                "Use a Garmin Personal API origin or a loopback mock.",
            ));
        }
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(5))
            .user_agent(concat!("garmin-mcp/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| unavailable())?;
        Ok(Self {
            base,
            key,
            http,
            token: Mutex::new(None),
            cache: Arc::new(cache),
        })
    }

    async fn token(&self, rejected: Option<&Arc<str>>) -> Result<Arc<str>> {
        let mut current = self.token.lock().await;
        if let Some(token) = current.as_ref()
            && token.expiration > Utc::now().timestamp() + 60
            && rejected.is_none_or(|value| !Arc::ptr_eq(value, &token.value))
        {
            return Ok(token.value.clone());
        }
        if self.key.is_empty() {
            return Err(key_invalid());
        }
        let response = self
            .http
            .post(self.url(TOKEN_PATH, &[]))
            .header(header::AUTHORIZATION, format!("ApiKey {}", self.key))
            .send()
            .await
            .map_err(|_| unavailable())?;
        check_status(&response, true, false)?;
        let bytes = body(response, 16 * 1024, "auth_failed").await?;
        let text = std::str::from_utf8(&bytes).unwrap_or_default().trim();
        let expiration = text
            .split('.')
            .nth(1)
            .and_then(|part| URL_SAFE_NO_PAD.decode(part).ok())
            .and_then(|payload| serde_json::from_slice::<Value>(&payload).ok())
            .and_then(|payload| payload["exp"].as_i64())
            .filter(|expiration| *expiration > Utc::now().timestamp());
        let Some(expiration) = expiration else {
            return Err(Failure::new(
                "auth_failed",
                "Garmin returned an unusable access token. Retry the request.",
            ));
        };
        let value: Arc<str> = Arc::from(text);
        *current = Some(Token {
            value: value.clone(),
            expiration,
        });
        Ok(value)
    }

    fn url(&self, path: &str, query: &[(&str, String)]) -> Url {
        let mut url = self.base.clone();
        url.set_path(path);
        if !query.is_empty() {
            let mut query = query.to_vec();
            // The order of repeated values remains intact.
            query.sort_by_key(|&(key, _)| key);
            url.query_pairs_mut().extend_pairs(query);
        }
        url
    }

    async fn send(&self, url: &Url, token: &str, accept: &str) -> Result<Response> {
        self.http
            .request(Method::GET, url.clone())
            .bearer_auth(token)
            .header(header::ACCEPT, accept)
            .send()
            .await
            .map_err(|_| unavailable())
    }

    pub async fn get(
        &self,
        path: &str,
        query: &[(&str, String)],
        accept: &str,
    ) -> Component<Response> {
        let url = self.url(path, query);
        let token = self.token(None).await.map_err(Missing::Error)?;
        let mut response = self
            .send(&url, &token, accept)
            .await
            .map_err(Missing::Error)?;
        if response.status() == StatusCode::UNAUTHORIZED {
            drop(response);
            let fresh = self.token(Some(&token)).await.map_err(Missing::Error)?;
            response = self
                .send(&url, &fresh, accept)
                .await
                .map_err(Missing::Error)?;
        }
        check_status(&response, false, is_activity_resource(path)).map_err(Missing::Error)?;
        if response.status() == StatusCode::NO_CONTENT {
            return Err(Missing::Upstream204);
        }
        Ok(response)
    }

    pub fn cache_key(&self, path: &str, query: &[(&str, String)], extension: &str) -> String {
        let url = self.url(path, query);
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, self.key.as_bytes());
        let hash = ring::hmac::sign(&key, url.as_str().as_bytes());
        format!("{}.{}", URL_SAFE_NO_PAD.encode(hash), extension)
    }

    pub fn cache_handle(&self) -> Arc<Cache> {
        self.cache.clone()
    }

    async fn cached(&self, key: &str, limit: usize) -> Option<Vec<u8>> {
        let (cache, key) = (self.cache.clone(), key.to_owned());
        tokio::task::spawn_blocking(move || cache.get(&key, limit))
            .await
            .ok()
            .flatten()
    }

    async fn save(&self, key: String, bytes: Vec<u8>, includes_today: bool) {
        let cache = self.cache.clone();
        let _ = tokio::task::spawn_blocking(move || cache.put(&key, &bytes, includes_today)).await;
    }

    pub async fn json(
        &self,
        path: &str,
        query: &[(&str, String)],
        includes_today: bool,
    ) -> Component<Value> {
        self.json_with_refresh(path, query, includes_today, false)
            .await
    }

    pub async fn json_with_refresh(
        &self,
        path: &str,
        query: &[(&str, String)],
        includes_today: bool,
        refresh: bool,
    ) -> Component<Value> {
        let key = self.cache_key(path, query, "json");
        if !refresh
            && let Some(bytes) = self.cached(&key, JSON_LIMIT).await
            && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
        {
            return if present(&value) {
                Ok(value)
            } else {
                Err(Missing::Empty)
            };
        }
        let response = self.get(path, query, "application/json").await?;
        let bytes = body(response, JSON_LIMIT, "response_too_large")
            .await
            .map_err(Missing::Error)?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Err(Missing::Empty);
        }
        let value = serde_json::from_slice(&bytes).map_err(|_| {
            Missing::Error(Failure::new(
                "upstream_unavailable",
                "Garmin returned invalid JSON. Retry the request.",
            ))
        })?;
        self.save(key, bytes, includes_today).await;
        if !present(&value) {
            return Err(Missing::Empty);
        }
        Ok(value)
    }
}

pub async fn body(mut response: Response, limit: usize, code: &'static str) -> Result<Vec<u8>> {
    let over_limit = || {
        Failure::new(
            code,
            "Garmin returned more data than this view can read. Request a smaller selection when available.",
        )
    };
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(over_limit());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if chunk.len() > limit - bytes.len() {
            return Err(over_limit());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn is_activity_resource(path: &str) -> bool {
    [
        "/activity-service/activity/",
        "/download-service/files/activity/",
    ]
    .into_iter()
    .filter_map(|prefix| path.strip_prefix(prefix))
    .any(|tail| tail.as_bytes().first().is_some_and(u8::is_ascii_digit))
}

fn key_invalid() -> Failure {
    Failure::new(
        "key_invalid",
        "Check or replace your Garmin Personal API key at https://connect.garmin.com/app/settings/personalApiToken.",
    )
}

fn unavailable() -> Failure {
    Failure::new(
        "upstream_unavailable",
        "Garmin Personal API is unavailable. Retry the request.",
    )
}

fn check_status(response: &Response, exchange: bool, activity: bool) -> Result<()> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    Err(match status.as_u16() {
        400..=401 | 403 if exchange => key_invalid(),
        400 => {
            Failure::invalid("Garmin rejected the query. Check the dates, filters or activity ID.")
        }
        401 => Failure::new(
            "auth_failed",
            "Garmin rejected the refreshed access token. Check the Personal API key.",
        ),
        403 => Failure::new(
            "access_denied",
            "Garmin denied access. Check this key's permissions.",
        ),
        404 if activity => Failure::new(
            "activity_not_found",
            "Garmin could not find this activity. Check the activity ID.",
        ),
        429 => {
            let retry = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|h| h.to_str().ok());
            let mut error = Failure::new(
                "rate_limited",
                "Garmin rate limited this request. Wait and retry.",
            );
            error.retry_after_seconds = retry.and_then(|value| {
                value.parse().ok().or_else(|| {
                    httpdate::parse_http_date(value).ok().map(|when| {
                        when.duration_since(std::time::SystemTime::now())
                            .unwrap_or_default()
                            .as_secs()
                    })
                })
            });
            error
        }
        _ => unavailable(),
    })
}
