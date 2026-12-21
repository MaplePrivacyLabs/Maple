//! Minimal client for Exa's Search (`/search`) and Contents (`/contents`) APIs.
//!
//! Maple uses Exa strictly for raw retrieval and page text extraction:
//! - `/search` requests query-focused `highlights` (never `summary`, `outputSchema`,
//!   or `subpages`), capped at 10 results so pricing remains predictable.
//! - `/contents` requests raw `text` only (never `highlights`, `summary`, or
//!   `subpages`), keeping per-page extraction at $0.001/page.
//! - `type: "lite"` is Exa's cached-only mode and rejects `contents.maxAgeHours`;
//!   when a caller explicitly requests `freshness_hours`, OpenSecret promotes the
//!   upstream search type from `lite` to `auto` rather than failing the turn.

use chrono::NaiveDate;
use reqwest::{header, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use std::{fmt, sync::Arc, time::Duration};
use url::Url;

use crate::kagi::sanitize_trace_id;
use crate::web::web_safety::normalize_public_https_url;

const EXA_API_BASE: &str = "https://api.exa.ai/";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const EXA_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const SEARCH_RESPONSE_LIMIT_BYTES: usize = 1024 * 1024;
const CONTENTS_RESPONSE_LIMIT_BYTES: usize = 5 * 1024 * 1024;
const ERROR_MESSAGE_LIMIT_CHARS: usize = 4 * 1024;
const DEFAULT_HIGHLIGHTS_MAX_CHARS: usize = 1_200;
pub(crate) const MAX_SEARCH_RESULTS: u8 = 10;
pub(crate) const MAX_OBJECTIVE_CHARS: usize = 1_000;
pub(crate) const MAX_CONTENTS_URLS: usize = 10;
pub(crate) const MAX_DOMAIN_FILTER_ITEMS: usize = 20;
pub(crate) const MAX_DOMAIN_VALUE_CHARS: usize = 256;
pub(crate) const MIN_FRESHNESS_HOURS: i32 = -1;
pub(crate) const MAX_FRESHNESS_HOURS: i32 = 720;
pub(crate) const DEFAULT_CONTENTS_MAX_CHARS: usize = 15_000;
pub(crate) const MIN_CONTENTS_MAX_CHARS: usize = 500;
pub(crate) const MAX_CONTENTS_MAX_CHARS: usize = 30_000;
const DEFAULT_LIVECRAWL_TIMEOUT_MS: u32 = 10_000;
const REQUEST_ID_HEADER: &str = "x-request-id";

#[derive(Debug, thiserror::Error)]
pub enum ExaError {
    #[error("Exa API key cannot be empty")]
    InvalidApiKey,

    #[error("Exa search query cannot be empty")]
    InvalidQuery,

    #[error("Exa parameter `{field}` is invalid")]
    InvalidParameter { field: &'static str },

    #[error("Exa contents requires between 1 and {MAX_CONTENTS_URLS} URLs (received {count})")]
    InvalidUrlCount { count: usize },

    #[error("Exa contents URL at index {index} is invalid: {reason}")]
    InvalidUrl { index: usize, reason: String },

    #[error("invalid Exa API base URL: {0}")]
    InvalidBaseUrl(#[from] url::ParseError),

    #[error("Exa {operation} request failed: {source}")]
    Request {
        operation: &'static str,
        #[source]
        source: reqwest::Error,
    },

    #[error("Exa {operation} response exceeded {limit_bytes} bytes (trace ID: {trace_id})")]
    ResponseTooLarge {
        operation: &'static str,
        limit_bytes: usize,
        trace_id: String,
    },

    #[error("Exa {operation} API returned HTTP {status} (trace ID: {trace_id})")]
    Api {
        operation: &'static str,
        status: StatusCode,
        message: String,
        trace_id: String,
    },

    #[error("invalid Exa {operation} response (trace ID: {trace_id})")]
    InvalidResponse {
        operation: &'static str,
        message: String,
        trace_id: String,
    },
}

/// Exa API client with a reusable connection pool and redacted credentials.
#[derive(Clone)]
pub struct ExaClient {
    client: reqwest::Client,
    api_key: Arc<str>,
    base_url: Url,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExaSearchType {
    #[default]
    Lite,
    Auto,
    Deep,
}

impl ExaSearchType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lite => "lite",
            Self::Auto => "auto",
            Self::Deep => "deep",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExaSearchCategory {
    News,
    Publication,
    Company,
    People,
    PersonalSite,
    FinancialReport,
}

impl ExaSearchCategory {
    pub const fn exa_wire_value(self) -> &'static str {
        match self {
            Self::News => "news",
            Self::Publication => "publication",
            Self::Company => "company",
            Self::People => "people",
            Self::PersonalSite => "personal site",
            Self::FinancialReport => "financial report",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ExaSearchOptions {
    pub query: String,
    pub objective: Option<String>,
    pub search_type: ExaSearchType,
    pub num_results: u8,
    pub category: Option<ExaSearchCategory>,
    pub include_domains: Option<Vec<String>>,
    pub exclude_domains: Option<Vec<String>>,
    pub published_after: Option<String>,
    pub published_before: Option<String>,
    pub freshness_hours: Option<i32>,
}

impl ExaSearchOptions {
    #[cfg(test)]
    pub fn basic(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            objective: None,
            search_type: ExaSearchType::Lite,
            num_results: MAX_SEARCH_RESULTS,
            category: None,
            include_domains: None,
            exclude_domains: None,
            published_after: None,
            published_before: None,
            freshness_hours: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ExaContentsOptions {
    pub urls: Vec<String>,
    pub freshness_hours: Option<i32>,
    pub max_characters: usize,
}

impl ExaClient {
    pub fn new(api_key: String) -> Result<Self, ExaError> {
        Self::new_with_base_url_inner(api_key, EXA_API_BASE)
    }

    #[cfg(test)]
    pub(crate) fn new_with_base_url_for_test(
        api_key: String,
        base_url: &str,
    ) -> Result<Self, ExaError> {
        Self::new_with_base_url_inner(api_key, base_url)
    }

    fn new_with_base_url_inner(api_key: String, base_url: &str) -> Result<Self, ExaError> {
        let api_key = api_key.trim().to_owned();
        if api_key.is_empty() {
            return Err(ExaError::InvalidApiKey);
        }

        let base_url = Url::parse(&format!("{}/", base_url.trim_end_matches('/')))?;
        let client = crate::http_client::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(EXA_REQUEST_TIMEOUT)
            .pool_max_idle_per_host(100)
            .user_agent("OpenSecret/0.1.0")
            .build()
            .map_err(|source| ExaError::Request {
                operation: "client initialization",
                source,
            })?;

        Ok(Self {
            client,
            api_key: Arc::from(api_key),
            base_url,
        })
    }

    /// Search Exa with curated options, requesting only query-relevant highlights.
    pub(crate) async fn search(
        &self,
        options: &ExaSearchOptions,
    ) -> Result<ExaSearchResponse, ExaError> {
        let query = options.query.trim();
        if query.is_empty() {
            return Err(ExaError::InvalidQuery);
        }
        validate_search_options(options)?;

        // Exa `type: "lite"` is cached-only and rejects `contents.maxAgeHours`.
        // When the caller explicitly requests freshness controls alongside `lite`,
        // promote to `auto` so the request succeeds without a wasted turn.
        let promoted_to_auto =
            options.search_type == ExaSearchType::Lite && options.freshness_hours.is_some();
        let effective_search_type = if promoted_to_auto {
            ExaSearchType::Auto
        } else {
            options.search_type
        };

        let start_published_date = options
            .published_after
            .as_deref()
            .map(|date| format!("{date}T00:00:00.000Z"));
        let end_published_date = options
            .published_before
            .as_deref()
            .map(|date| format!("{date}T23:59:59.999Z"));

        let objective = options.objective.as_deref().map(str::trim);

        let request = SearchRequest {
            query,
            objective,
            search_type: effective_search_type.as_str(),
            num_results: options.num_results,
            category: options.category.map(ExaSearchCategory::exa_wire_value),
            include_domains: options.include_domains.as_deref(),
            exclude_domains: options.exclude_domains.as_deref(),
            start_published_date: start_published_date.as_deref(),
            end_published_date: end_published_date.as_deref(),
            contents: SearchContentsRequest {
                highlights: HighlightsRequest {
                    max_characters: DEFAULT_HIGHLIGHTS_MAX_CHARS,
                },
                max_age_hours: if effective_search_type == ExaSearchType::Lite {
                    None
                } else {
                    options.freshness_hours
                },
            },
        };

        let response = self
            .send_json("search", self.endpoint("search")?, &request)
            .await?;

        let mut parsed: ExaSearchResponse =
            parse_response(response, "search", SEARCH_RESPONSE_LIMIT_BYTES).await?;
        parsed.requested_search_type = options.search_type;
        parsed.effective_search_type = effective_search_type;
        parsed.promoted_to_auto = promoted_to_auto;
        Ok(parsed)
    }

    /// Fetch raw page text/Markdown for one to ten public HTTPS URLs.
    pub(crate) async fn contents(
        &self,
        options: &ExaContentsOptions,
    ) -> Result<ExaContentsResponse, ExaError> {
        let urls = normalize_contents_urls(&options.urls)?;
        if options
            .freshness_hours
            .is_some_and(|hours| !(MIN_FRESHNESS_HOURS..=MAX_FRESHNESS_HOURS).contains(&hours))
        {
            return Err(ExaError::InvalidParameter {
                field: "freshness_hours",
            });
        }
        if !(MIN_CONTENTS_MAX_CHARS..=MAX_CONTENTS_MAX_CHARS).contains(&options.max_characters) {
            return Err(ExaError::InvalidParameter {
                field: "max_characters",
            });
        }

        let request = ContentsRequest {
            urls: &urls,
            text: TextContentsRequest {
                max_characters: options.max_characters,
            },
            max_age_hours: options.freshness_hours,
            livecrawl_timeout: DEFAULT_LIVECRAWL_TIMEOUT_MS,
        };

        let response = self
            .send_json("contents", self.endpoint("contents")?, &request)
            .await?;

        parse_response(response, "contents", CONTENTS_RESPONSE_LIMIT_BYTES).await
    }

    async fn send_json<T: Serialize + ?Sized>(
        &self,
        operation: &'static str,
        endpoint: Url,
        payload: &T,
    ) -> Result<reqwest::Response, ExaError> {
        self.client
            .post(endpoint)
            .header("x-api-key", self.api_key.as_ref())
            .header(header::ACCEPT, "application/json")
            .json(payload)
            .timeout(EXA_REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|source| ExaError::Request { operation, source })
    }

    fn endpoint(&self, path: &'static str) -> Result<Url, ExaError> {
        Ok(self.base_url.join(path)?)
    }
}

impl fmt::Debug for ExaClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExaClient")
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExaSearchResponse {
    #[serde(
        default,
        rename = "requestId",
        deserialize_with = "deserialize_optional_trace"
    )]
    pub request_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub results: Vec<ExaSearchResult>,
    #[serde(skip)]
    pub requested_search_type: ExaSearchType,
    #[serde(skip)]
    pub effective_search_type: ExaSearchType,
    #[serde(skip)]
    pub promoted_to_auto: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExaSearchResult {
    pub url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(default, rename = "publishedDate")]
    pub published_date: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub highlights: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExaContentsResponse {
    #[serde(
        default,
        rename = "requestId",
        deserialize_with = "deserialize_optional_trace"
    )]
    pub request_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub results: Vec<ExaContentResult>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub statuses: Vec<ExaContentStatus>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExaContentResult {
    pub url: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, rename = "publishedDate")]
    pub published_date: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExaContentStatus {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub error: Option<ExaContentStatusError>,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct ExaContentStatusError {
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default, rename = "httpStatusCode")]
    pub http_status_code: Option<u16>,
}

#[derive(Serialize)]
struct SearchRequest<'a> {
    query: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    objective: Option<&'a str>,
    #[serde(rename = "type")]
    search_type: &'static str,
    #[serde(rename = "numResults")]
    num_results: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<&'static str>,
    #[serde(rename = "includeDomains", skip_serializing_if = "Option::is_none")]
    include_domains: Option<&'a [String]>,
    #[serde(rename = "excludeDomains", skip_serializing_if = "Option::is_none")]
    exclude_domains: Option<&'a [String]>,
    #[serde(rename = "startPublishedDate", skip_serializing_if = "Option::is_none")]
    start_published_date: Option<&'a str>,
    #[serde(rename = "endPublishedDate", skip_serializing_if = "Option::is_none")]
    end_published_date: Option<&'a str>,
    contents: SearchContentsRequest,
}

#[derive(Serialize)]
struct SearchContentsRequest {
    highlights: HighlightsRequest,
    #[serde(rename = "maxAgeHours", skip_serializing_if = "Option::is_none")]
    max_age_hours: Option<i32>,
}

#[derive(Serialize)]
struct HighlightsRequest {
    #[serde(rename = "maxCharacters")]
    max_characters: usize,
}

#[derive(Serialize)]
struct ContentsRequest<'a> {
    urls: &'a [String],
    text: TextContentsRequest,
    #[serde(rename = "maxAgeHours", skip_serializing_if = "Option::is_none")]
    max_age_hours: Option<i32>,
    #[serde(rename = "livecrawlTimeout")]
    livecrawl_timeout: u32,
}

#[derive(Serialize)]
struct TextContentsRequest {
    #[serde(rename = "maxCharacters")]
    max_characters: usize,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_optional_trace<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.map(|trace| sanitize_trace_id(&trace)))
}

fn validate_search_options(options: &ExaSearchOptions) -> Result<(), ExaError> {
    if let Some(objective) = options.objective.as_deref() {
        let trimmed = objective.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > MAX_OBJECTIVE_CHARS
            || trimmed.chars().any(char::is_control)
        {
            return Err(ExaError::InvalidParameter { field: "objective" });
        }
    }
    if options.num_results == 0 || options.num_results > MAX_SEARCH_RESULTS {
        return Err(ExaError::InvalidParameter {
            field: "num_results",
        });
    }
    if options
        .freshness_hours
        .is_some_and(|hours| !(MIN_FRESHNESS_HOURS..=MAX_FRESHNESS_HOURS).contains(&hours))
    {
        return Err(ExaError::InvalidParameter {
            field: "freshness_hours",
        });
    }
    validate_domain_list(&options.include_domains, "include_domains")?;
    validate_domain_list(&options.exclude_domains, "exclude_domains")?;
    validate_date_range(
        options.published_after.as_deref(),
        options.published_before.as_deref(),
    )?;

    let has_dates = options.published_after.is_some() || options.published_before.is_some();
    if has_dates
        && matches!(
            options.category,
            Some(ExaSearchCategory::Company | ExaSearchCategory::People)
        )
    {
        return Err(ExaError::InvalidParameter { field: "category" });
    }
    if options.exclude_domains.is_some()
        && matches!(options.category, Some(ExaSearchCategory::People))
    {
        return Err(ExaError::InvalidParameter {
            field: "exclude_domains",
        });
    }

    Ok(())
}

fn validate_domain_list(
    domains: &Option<Vec<String>>,
    field: &'static str,
) -> Result<(), ExaError> {
    let Some(domains) = domains else {
        return Ok(());
    };
    if domains.is_empty() || domains.len() > MAX_DOMAIN_FILTER_ITEMS {
        return Err(ExaError::InvalidParameter { field });
    }
    for domain in domains {
        if domain.trim().is_empty()
            || domain.chars().count() > MAX_DOMAIN_VALUE_CHARS
            || domain.chars().any(char::is_control)
        {
            return Err(ExaError::InvalidParameter { field });
        }
    }
    Ok(())
}

fn validate_date_range(after: Option<&str>, before: Option<&str>) -> Result<(), ExaError> {
    let after = after
        .map(|value| NaiveDate::parse_from_str(value, "%Y-%m-%d"))
        .transpose()
        .map_err(|_| ExaError::InvalidParameter {
            field: "published_after",
        })?;
    let before = before
        .map(|value| NaiveDate::parse_from_str(value, "%Y-%m-%d"))
        .transpose()
        .map_err(|_| ExaError::InvalidParameter {
            field: "published_before",
        })?;
    if after
        .zip(before)
        .is_some_and(|(after, before)| after > before)
    {
        return Err(ExaError::InvalidParameter {
            field: "published_after",
        });
    }
    Ok(())
}

fn normalize_contents_urls(urls: &[String]) -> Result<Vec<String>, ExaError> {
    if urls.is_empty() || urls.len() > MAX_CONTENTS_URLS {
        return Err(ExaError::InvalidUrlCount { count: urls.len() });
    }

    urls.iter()
        .enumerate()
        .map(|(index, raw_url)| {
            normalize_public_https_url(raw_url).map_err(|error| ExaError::InvalidUrl {
                index,
                reason: error.to_string(),
            })
        })
        .collect()
}

async fn parse_response<T: DeserializeOwned>(
    response: reqwest::Response,
    operation: &'static str,
    response_limit: usize,
) -> Result<T, ExaError> {
    let status = response.status();
    let header_trace = response
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(sanitize_trace_id);
    let body = read_bounded_body(response, operation, response_limit, &header_trace).await?;
    let body_trace = trace_from_body(&body);
    let trace_id = body_trace
        .or(header_trace)
        .unwrap_or_else(|| "unavailable".to_owned());

    if !status.is_success() {
        return Err(ExaError::Api {
            operation,
            status,
            message: api_error_message(&body),
            trace_id,
        });
    }

    serde_json::from_slice(&body).map_err(|error| ExaError::InvalidResponse {
        operation,
        message: error.to_string(),
        trace_id,
    })
}

async fn read_bounded_body(
    mut response: reqwest::Response,
    operation: &'static str,
    response_limit: usize,
    trace: &Option<String>,
) -> Result<Vec<u8>, ExaError> {
    if response
        .content_length()
        .is_some_and(|length| length > response_limit as u64)
    {
        return Err(ExaError::ResponseTooLarge {
            operation,
            limit_bytes: response_limit,
            trace_id: trace.clone().unwrap_or_else(|| "unavailable".to_owned()),
        });
    }

    let initial_capacity = response
        .content_length()
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(0)
        .min(response_limit);
    let mut body = Vec::with_capacity(initial_capacity);

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|source| ExaError::Request { operation, source })?
    {
        if body.len().saturating_add(chunk.len()) > response_limit {
            return Err(ExaError::ResponseTooLarge {
                operation,
                limit_bytes: response_limit,
                trace_id: trace.clone().unwrap_or_else(|| "unavailable".to_owned()),
            });
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

fn trace_from_body(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()?
        .get("requestId")?
        .as_str()
        .map(sanitize_trace_id)
}

fn api_error_message(body: &[u8]) -> String {
    let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|value| {
            value
                .get("error")
                .and_then(serde_json::Value::as_str)
                .or_else(|| value.get("message").and_then(serde_json::Value::as_str))
        })
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            let text = String::from_utf8_lossy(body).trim().to_owned();
            if text.is_empty() {
                "empty error response".to_owned()
            } else {
                text
            }
        });

    let mut chars = message.chars();
    let truncated: String = chars.by_ref().take(ERROR_MESSAGE_LIMIT_CHARS).collect();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        http::{HeaderMap, StatusCode as AxumStatusCode},
        routing::post,
        Json, Router,
    };
    use serde_json::{json, Value};
    use tokio::net::TcpListener;

    async fn test_server(router: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn search_defaults_to_lite_with_highlights_and_no_max_age_hours() {
        async fn handler(headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
            assert_eq!(headers.get("x-api-key").unwrap(), "exa-secret");
            assert_eq!(
                body,
                json!({
                    "query": "rust tokio select",
                    "type": "lite",
                    "numResults": 10,
                    "contents": {
                        "highlights": {
                            "maxCharacters": DEFAULT_HIGHLIGHTS_MAX_CHARS
                        }
                    }
                })
            );
            Json(json!({
                "requestId": "req-lite-123",
                "results": [{
                    "url": "https://tokio.rs/tokio/tutorial/select",
                    "title": "Select | Tokio",
                    "publishedDate": "2025-04-12T00:00:00.000Z",
                    "author": "Tokio Team",
                    "highlights": ["Select allows waiting on multiple async computations."]
                }]
            }))
        }

        let router = Router::new().route("/search", post(handler));
        let (base_url, server) = test_server(router).await;
        let client =
            ExaClient::new_with_base_url_for_test("exa-secret".to_owned(), &base_url).unwrap();

        let response = client
            .search(&ExaSearchOptions::basic(" rust tokio select "))
            .await
            .unwrap();
        assert_eq!(response.request_id.as_deref(), Some("req-lite-123"));
        assert_eq!(response.requested_search_type, ExaSearchType::Lite);
        assert_eq!(response.effective_search_type, ExaSearchType::Lite);
        assert!(!response.promoted_to_auto);
        assert_eq!(response.results.len(), 1);
        assert_eq!(response.results[0].highlights.len(), 1);
        server.abort();
    }

    #[tokio::test]
    async fn search_promotes_lite_to_auto_when_freshness_hours_is_set() {
        async fn handler(Json(body): Json<Value>) -> Json<Value> {
            assert_eq!(body["type"], "auto");
            assert_eq!(body["contents"]["maxAgeHours"], 0);
            assert_eq!(body["category"], "financial report");
            assert_eq!(body["startPublishedDate"], "2026-01-01T00:00:00.000Z");
            assert_eq!(body["endPublishedDate"], "2026-12-31T23:59:59.999Z");
            assert!(body.get("summary").is_none());
            assert!(body.get("outputSchema").is_none());
            Json(json!({ "requestId": "req-promoted", "results": [] }))
        }

        let router = Router::new().route("/search", post(handler));
        let (base_url, server) = test_server(router).await;
        let client =
            ExaClient::new_with_base_url_for_test("exa-secret".to_owned(), &base_url).unwrap();

        let mut options = ExaSearchOptions::basic("latest q4 earnings");
        options.category = Some(ExaSearchCategory::FinancialReport);
        options.published_after = Some("2026-01-01".to_owned());
        options.published_before = Some("2026-12-31".to_owned());
        options.freshness_hours = Some(0);

        let response = client.search(&options).await.unwrap();
        assert_eq!(response.requested_search_type, ExaSearchType::Lite);
        assert_eq!(response.effective_search_type, ExaSearchType::Auto);
        assert!(response.promoted_to_auto);
        server.abort();
    }

    #[tokio::test]
    async fn search_supports_deep_without_summary_or_output_schema() {
        async fn handler(Json(body): Json<Value>) -> Json<Value> {
            assert_eq!(body["type"], "deep");
            assert_eq!(body["contents"]["maxAgeHours"], 24);
            assert!(body.get("outputSchema").is_none());
            assert!(body["contents"].get("summary").is_none());
            Json(json!({ "requestId": "req-deep", "results": [] }))
        }

        let router = Router::new().route("/search", post(handler));
        let (base_url, server) = test_server(router).await;
        let client =
            ExaClient::new_with_base_url_for_test("exa-secret".to_owned(), &base_url).unwrap();

        let mut options = ExaSearchOptions::basic("deep multi-hop topic");
        options.search_type = ExaSearchType::Deep;
        options.freshness_hours = Some(24);

        let response = client.search(&options).await.unwrap();
        assert_eq!(response.effective_search_type, ExaSearchType::Deep);
        assert!(!response.promoted_to_auto);
        server.abort();
    }

    #[tokio::test]
    async fn search_rejects_incompatible_category_filters() {
        let client = ExaClient::new("exa-secret".to_owned()).unwrap();

        let mut company_with_dates = ExaSearchOptions::basic("maple");
        company_with_dates.category = Some(ExaSearchCategory::Company);
        company_with_dates.published_after = Some("2026-01-01".to_owned());
        assert!(matches!(
            client.search(&company_with_dates).await,
            Err(ExaError::InvalidParameter { field: "category" })
        ));

        let mut people_with_exclude = ExaSearchOptions::basic("engineer");
        people_with_exclude.category = Some(ExaSearchCategory::People);
        people_with_exclude.exclude_domains = Some(vec!["example.com".to_owned()]);
        assert!(matches!(
            client.search(&people_with_exclude).await,
            Err(ExaError::InvalidParameter {
                field: "exclude_domains"
            })
        ));

        let mut blank_objective = ExaSearchOptions::basic("maple");
        blank_objective.objective = Some("   ".to_owned());
        assert!(matches!(
            client.search(&blank_objective).await,
            Err(ExaError::InvalidParameter { field: "objective" })
        ));
    }

    #[tokio::test]
    async fn search_forwards_objective_on_lite_without_promoting_to_auto() {
        async fn handler(Json(body): Json<Value>) -> Json<Value> {
            assert_eq!(body["type"], "lite");
            assert_eq!(body["query"], "nfl week 16 injury report");
            assert_eq!(
                body["objective"],
                "Prefer the most recent official injury report and live sports pages"
            );
            assert!(body["contents"].get("maxAgeHours").is_none());
            Json(json!({ "requestId": "req-lite-obj", "results": [] }))
        }

        let router = Router::new().route("/search", post(handler));
        let (base_url, server) = test_server(router).await;
        let client =
            ExaClient::new_with_base_url_for_test("exa-secret".to_owned(), &base_url).unwrap();

        let mut options = ExaSearchOptions::basic("nfl week 16 injury report");
        options.objective = Some(
            "  Prefer the most recent official injury report and live sports pages  ".to_owned(),
        );

        let response = client.search(&options).await.unwrap();
        assert_eq!(response.requested_search_type, ExaSearchType::Lite);
        assert_eq!(response.effective_search_type, ExaSearchType::Lite);
        assert!(!response.promoted_to_auto);
        server.abort();
    }

    #[tokio::test]
    async fn contents_sends_text_only_and_parses_statuses() {
        async fn handler(headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
            assert_eq!(headers.get("x-api-key").unwrap(), "exa-secret");
            assert_eq!(
                body,
                json!({
                    "urls": ["https://example.com/one", "https://example.com/two"],
                    "text": { "maxCharacters": 12000 },
                    "maxAgeHours": 24,
                    "livecrawlTimeout": DEFAULT_LIVECRAWL_TIMEOUT_MS
                })
            );
            Json(json!({
                "requestId": "req-contents-1",
                "results": [{
                    "url": "https://example.com/one",
                    "title": "Page One",
                    "text": "# One\nHello world"
                }],
                "statuses": [
                    { "id": "https://example.com/one", "status": "success", "source": "cached" },
                    { "id": "https://example.com/two", "status": "error", "error": { "tag": "CRAWL_TIMEOUT", "httpStatusCode": 504 } }
                ]
            }))
        }

        let router = Router::new().route("/contents", post(handler));
        let (base_url, server) = test_server(router).await;
        let client =
            ExaClient::new_with_base_url_for_test("exa-secret".to_owned(), &base_url).unwrap();

        let response = client
            .contents(&ExaContentsOptions {
                urls: vec![
                    "https://example.com/one".to_owned(),
                    "https://example.com/two".to_owned(),
                ],
                freshness_hours: Some(24),
                max_characters: 12_000,
            })
            .await
            .unwrap();
        assert_eq!(response.request_id.as_deref(), Some("req-contents-1"));
        assert_eq!(response.results.len(), 1);
        assert_eq!(response.statuses.len(), 2);
        assert_eq!(response.statuses[0].source.as_deref(), Some("cached"));
        assert_eq!(response.statuses[1].status, "error");
        server.abort();
    }

    #[tokio::test]
    async fn api_error_maps_status_and_trace_id() {
        async fn handler() -> (AxumStatusCode, Json<Value>) {
            (
                AxumStatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "requestId": "rate-trace-1", "error": "rate limit exceeded" })),
            )
        }

        let router = Router::new().route("/search", post(handler));
        let (base_url, server) = test_server(router).await;
        let client =
            ExaClient::new_with_base_url_for_test("exa-secret".to_owned(), &base_url).unwrap();

        let err = client
            .search(&ExaSearchOptions::basic("test"))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ExaError::Api {
                status: StatusCode::TOO_MANY_REQUESTS,
                ref trace_id,
                ..
            } if trace_id == "rate-trace-1"
        ));
        server.abort();
    }

    #[test]
    fn debug_redacts_api_key() {
        let client = ExaClient::new("super-secret-exa-key".to_owned()).unwrap();
        let debug = format!("{client:?}");
        assert!(!debug.contains("super-secret-exa-key"));
        assert!(debug.contains("[REDACTED]"));
    }
}
