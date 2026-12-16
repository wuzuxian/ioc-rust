//! Request/response model shared by every transport adapter.

use std::collections::HashMap;

use serde::de::DeserializeOwned;
use serde::Serialize;
use spring::{SpringError, SpringResult};

/// HTTP verb understood by [`crate::RouteDef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Delete,
    Patch,
    Head,
    Options,
}

impl HttpMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
            Self::Patch => "PATCH",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_uppercase().as_str() {
            "GET" => Some(Self::Get),
            "POST" => Some(Self::Post),
            "PUT" => Some(Self::Put),
            "DELETE" => Some(Self::Delete),
            "PATCH" => Some(Self::Patch),
            "HEAD" => Some(Self::Head),
            "OPTIONS" => Some(Self::Options),
            _ => None,
        }
    }
}

/// Small ordered header collection with case-insensitive lookup. HTTP/1
/// header names are case-insensitive and adapters may not preserve the exact
/// casing the client sent, so lookups never rely on it.
#[derive(Debug, Clone, Default)]
pub struct HeaderMap {
    entries: Vec<(String, String)>,
}

impl HeaderMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.entries.push((name.into(), value.into()));
    }

    /// First value for `name`, ignoring ASCII case.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Every value for `name`, ignoring ASCII case, in arrival order.
    pub fn get_all(&self, name: &str) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A framework-agnostic incoming request. The adapter fills every field; the
/// route parameters are set once the adapter matched the path template.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: HttpMethod,
    /// Percent-decoded request path without the query string, always
    /// starting with `/`.
    pub path: String,
    /// Raw query string without the leading `?`; may be empty.
    pub raw_query: String,
    headers: HeaderMap,
    body: Vec<u8>,
    path_params: HashMap<String, String>,
}

impl Request {
    pub fn new(method: HttpMethod, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            raw_query: String::new(),
            headers: HeaderMap::new(),
            body: Vec::new(),
            path_params: HashMap::new(),
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.add(name, value);
        self
    }

    pub fn with_raw_query(mut self, raw_query: impl Into<String>) -> Self {
        self.raw_query = raw_query.into();
        self
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    pub fn with_path_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.path_params.insert(name.into(), value.into());
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// First decoded value for `name`; `+` is treated as a space, matching
    /// form-style query encoding.
    pub fn query_param(&self, name: &str) -> Option<String> {
        self.query_params(name).into_iter().next()
    }

    /// Every decoded value for `name`, in arrival order.
    pub fn query_params(&self, name: &str) -> Vec<String> {
        parse_query(&self.raw_query)
            .into_iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value)
            .collect()
    }

    /// All query pairs decoded, in arrival order.
    pub fn query(&self) -> Vec<(String, String)> {
        parse_query(&self.raw_query)
    }

    /// Decoded route parameter; fails with [`SpringError::Other`] when the
    /// current route template does not contain `name`.
    pub fn path_param(&self, name: &str) -> SpringResult<&str> {
        self.path_params
            .get(name)
            .map(|value| value.as_str())
            .ok_or_else(|| SpringError::Other {
                message: format!("request `{}` has no path parameter `{name}`", self.path),
            })
    }

    pub fn body_bytes(&self) -> &[u8] {
        &self.body
    }

    pub fn body_string(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Deserializes the body as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> SpringResult<T> {
        serde_json::from_slice(&self.body).map_err(|error| SpringError::Other {
            message: format!("invalid JSON body: {error}"),
        })
    }
}

/// Decodes `key=value&key=value` pairs; `+` becomes a space.
fn parse_query(raw: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for piece in raw.split('&') {
        if piece.is_empty() {
            continue;
        }
        let (key, value) = match piece.split_once('=') {
            Some((key, value)) => (key, value),
            None => (piece, ""),
        };
        pairs.push((percent_decode(key, true), percent_decode(value, true)));
    }
    pairs
}

/// Decodes `%XX` escapes (and `+` as space when asked). Public so adapters
/// can normalize raw path segments before filling [`Request::path`].
pub fn percent_decode(input: &str, plus_as_space: bool) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let high = hex_value(bytes[index + 1]);
                let low = hex_value(bytes[index + 2]);
                match (high, low) {
                    (Some(high), Some(low)) => {
                        output.push(high * 16 + low);
                        index += 3;
                    }
                    _ => {
                        output.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            b'+' if plus_as_space => {
                output.push(b' ');
                index += 1;
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// An outgoing response. Adapters map `status`/headers/body onto their own
/// response types verbatim.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: Vec::new(),
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.add(name, value);
        self
    }

    pub fn set_header(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.headers.add(name, value);
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn body_bytes(&self) -> &[u8] {
        &self.body
    }

    pub fn body_string(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn text(status: u16, content: impl Into<String>) -> Self {
        Self::new(status)
            .with_header("content-type", "text/plain; charset=utf-8")
            .with_body(content.into().into_bytes())
    }

    /// Serializes `value` as the JSON body with an `application/json`
    /// content type.
    pub fn json<T: Serialize>(status: u16, value: &T) -> SpringResult<Self> {
        let body = serde_json::to_vec(value).map_err(|error| SpringError::Other {
            message: format!("cannot serialize response body: {error}"),
        })?;
        Ok(Self::new(status)
            .with_header("content-type", "application/json")
            .with_body(body))
    }

    /// JSON error payload shaped as `{"error": message}`.
    pub fn error(status: u16, message: impl Into<String>) -> Self {
        let payload = serde_json::json!({ "error": message.into() });
        let body = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec());
        Self::new(status)
            .with_header("content-type", "application/json")
            .with_body(body)
    }

    /// Maps a handler failure onto a 500 response. Adapters call this when
    /// `Handler::handle` returns `Err`.
    pub fn from_error(error: &SpringError) -> Self {
        Self::error(500, error.to_string())
    }

    /// Standard reason phrase; adapters that need one use this so statuses
    /// stay consistent across engines.
    pub fn reason_phrase(status: u16) -> &'static str {
        match status {
            100 => "Continue",
            101 => "Switching Protocols",
            200 => "OK",
            201 => "Created",
            202 => "Accepted",
            204 => "No Content",
            301 => "Moved Permanently",
            302 => "Found",
            304 => "Not Modified",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            415 => "Unsupported Media Type",
            422 => "Unprocessable Entity",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            501 => "Not Implemented",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            _ => "Unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_are_case_insensitive() {
        let headers = HeaderMap::new();
        let mut headers = headers;
        headers.add("Content-Type", "application/json");
        assert_eq!(headers.get("content-TYPE"), Some("application/json"));
        assert_eq!(headers.get("accept"), None);
    }

    #[test]
    fn query_params_decode_and_repeat() {
        let request = Request::new(HttpMethod::Get, "/search")
            .with_raw_query("q=a%20b+c&tag=rust&tag=web&empty=");
        assert_eq!(request.query_param("q").as_deref(), Some("a b c"));
        assert_eq!(request.query_params("tag"), vec!["rust", "web"]);
        assert_eq!(request.query_param("empty").as_deref(), Some(""));
        assert_eq!(request.query_param("missing"), None);
    }

    #[test]
    fn json_body_roundtrip() {
        let request = Request::new(HttpMethod::Post, "/users")
            .with_header("content-type", "application/json")
            .with_body(br#"{"name": "alice"}"#.to_vec());
        let value: HashMap<String, String> = request.json().unwrap();
        assert_eq!(value.get("name").map(String::as_str), Some("alice"));
    }

    #[test]
    fn response_error_payload() {
        let response = Response::error(422, "boom");
        assert_eq!(response.status, 422);
        assert_eq!(response.header("content-type"), Some("application/json"));
        assert!(response.body_string().contains("boom"));
    }
}
