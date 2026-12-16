use std::{
    error::Error,
    fmt,
    fmt::{
        Display,
        Formatter,
    },
    mem,
    time::Duration,
};

use anyhow::{
    Context,
    ensure,
};
use reqwest::{
    Client,
    ClientBuilder,
    Method,
    RequestBuilder,
    StatusCode,
    Url,
    header::HeaderMap,
    redirect::Policy,
};
use serde::{
    Deserialize,
    Serialize,
    de::DeserializeOwned,
};

// Constants/Statics
const CONNECTION_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_MAX_RESPONSE_BODY_BYTES: usize = 4 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

// Structs
/// Resolves request paths with [`Url::join`]. For typed responses, a decoded envelope's
/// `success` flag takes precedence over the HTTP status, and missing `data` decodes as JSON `null`.
/// Response bodies over 4 MiB are rejected; the `*_with_max_response_body_bytes` methods take another limit.
#[derive(Debug)]
pub struct ApiClient {
    base_url: Url,
    client: Client,
}

impl ApiClient {
    pub fn new(base_url: &str) -> anyhow::Result<Self> {
        Self::with_default_headers(base_url, HeaderMap::new())
    }

    // Private methods
    async fn request_json<D: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        data: Option<&D>,
    ) -> anyhow::Result<T> {
        let mut request = self.build_request(method, path)?;
        if let Some(data) = data {
            request = request.json(data);
        }

        self.send_request(request, DEFAULT_MAX_RESPONSE_BODY_BYTES)?
            .await?
            .into_data()
    }

    // Keep the request builder out of the future stored for each pending response.
    fn send_request(
        &self,
        request_builder: RequestBuilder,
        max_response_body_bytes: usize,
    ) -> anyhow::Result<impl Future<Output = anyhow::Result<RawApiResponse>>> {
        let request = request_builder.build().context("failed to build API request")?;
        let method = request.method().clone();
        let url: Box<str> = request.url().as_str().into();
        let pending = self.client.execute(request);
        Ok(async move {
            let mut response = pending
                .await
                .with_context(|| format!("failed to send API request {method} {url}"))?;

            let content_length = response.content_length().unwrap_or(0);
            ensure!(
                content_length <= max_response_body_bytes as u64,
                "API response Content-Length {content_length} exceeds maximum of {max_response_body_bytes} bytes for {method} {url}"
            );

            let mut body = Vec::with_capacity(usize::try_from(content_length)?);
            while let Some(chunk) = response
                .chunk()
                .await
                .with_context(|| format!("failed to read API response body for {method} {url}"))?
            {
                let remaining_capacity = max_response_body_bytes - body.len();
                ensure!(
                    chunk.len() <= remaining_capacity,
                    "API response body exceeds maximum of {max_response_body_bytes} bytes for {method} {url}"
                );

                body.extend_from_slice(&chunk);
            }

            Ok(RawApiResponse {
                body,
                headers: mem::take(response.headers_mut()),
                status: response.status(),
            })
        })
    }

    // Public methods
    pub fn build_request(&self, method: Method, path: &str) -> anyhow::Result<RequestBuilder> {
        Ok(self.client.request(method, self.base_url.join(path)?))
    }

    /// Lets the caller configure what this client does not own, such as TLS. The redirect
    /// policy, pool idle timeout and total request timeout set on `client_builder` are overridden.
    pub fn from_client_builder(base_url: &str, client_builder: ClientBuilder) -> anyhow::Result<Self> {
        let base_url = Url::parse(base_url).context("invalid API base URL")?;
        ensure!(
            matches!(base_url.scheme(), "http" | "https"),
            "API base URL must use HTTP or HTTPS"
        );

        let client = client_builder
            .pool_idle_timeout(CONNECTION_POOL_IDLE_TIMEOUT)
            .redirect(Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()?;

        Ok(Self { base_url, client })
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
        self.request_json::<(), T>(Method::GET, path, None).await
    }

    pub async fn patch<D: Serialize, T: DeserializeOwned>(&self, path: &str, data: Option<&D>) -> anyhow::Result<T> {
        self.request_json(Method::PATCH, path, data).await
    }

    pub async fn post<D: Serialize, T: DeserializeOwned>(&self, path: &str, data: Option<&D>) -> anyhow::Result<T> {
        self.request_json(Method::POST, path, data).await
    }

    pub async fn request<T: DeserializeOwned>(&self, request_builder: RequestBuilder) -> anyhow::Result<T> {
        self.send_request(request_builder, DEFAULT_MAX_RESPONSE_BODY_BYTES)?
            .await?
            .into_data()
    }

    pub async fn request_raw(&self, request_builder: RequestBuilder) -> anyhow::Result<RawApiResponse> {
        self.send_request(request_builder, DEFAULT_MAX_RESPONSE_BODY_BYTES)?
            .await
    }

    pub async fn request_raw_with_max_response_body_bytes(
        &self,
        request_builder: RequestBuilder,
        max_response_body_bytes: usize,
    ) -> anyhow::Result<RawApiResponse> {
        self.send_request(request_builder, max_response_body_bytes)?.await
    }

    pub async fn request_with_max_response_body_bytes<T: DeserializeOwned>(
        &self,
        request_builder: RequestBuilder,
        max_response_body_bytes: usize,
    ) -> anyhow::Result<T> {
        self.send_request(request_builder, max_response_body_bytes)?
            .await?
            .into_data()
    }

    pub fn with_default_headers(base_url: &str, default_headers: HeaderMap) -> anyhow::Result<Self> {
        Self::from_client_builder(base_url, Client::builder().default_headers(default_headers))
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiResponseEnvelope {
    data: Option<serde_json::Value>,
    error_code: Option<String>,
    error_data: Option<serde_json::Value>,
    message: Option<String>,
    request_id: Option<String>,
    success: bool,
}

/// Downcast an [`anyhow::Error`] to this type for a failed envelope. A non-success HTTP
/// response with an undecodable envelope carries only `status`.
#[derive(Debug)]
pub struct ApiResponseError {
    pub error_code: Option<String>,

    /// The shape depends on `error_code`, e.g. field issues for `validationFailed`.
    pub error_data: Option<serde_json::Value>,

    /// Localized by the server using `Accept-Language`. Use `error_code` for programmatic decisions.
    pub message: Option<String>,

    /// Correlates the response with the server's request logs.
    pub request_id: Option<String>,
    pub status: StatusCode,
}

impl Display for ApiResponseError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "API request failed with HTTP {}", self.status)?;
        if let Some(error_code) = &self.error_code {
            write!(formatter, " ({error_code})")?;
        }

        if let Some(message) = &self.message {
            write!(formatter, ": {message}")?;
        }

        if let Some(request_id) = &self.request_id {
            write!(formatter, " [request ID: {request_id}]")?;
        }

        Ok(())
    }
}

impl Error for ApiResponseError {}

impl ApiResponseError {
    // Private methods
    fn from_envelope(envelope: ApiResponseEnvelope, status: StatusCode) -> Self {
        Self {
            error_code: envelope.error_code,
            error_data: envelope.error_data,
            message: envelope.message,
            request_id: envelope.request_id,
            status,
        }
    }

    // Public methods

    #[must_use]
    pub fn has_error_code(error: &anyhow::Error, error_code: &str) -> bool {
        error
            .downcast_ref::<Self>()
            .is_some_and(|error| error.error_code.as_deref() == Some(error_code))
    }

    #[must_use]
    pub fn is_client_error(error: &anyhow::Error) -> bool {
        error
            .downcast_ref::<Self>()
            .is_some_and(|error| error.status.is_client_error())
    }
}

#[derive(Debug)]
pub struct RawApiResponse {
    pub body: Vec<u8>,
    pub headers: HeaderMap,
    pub status: StatusCode,
}

impl RawApiResponse {
    fn into_data<T: DeserializeOwned>(self) -> anyhow::Result<T> {
        let envelope: ApiResponseEnvelope = match serde_json::from_slice(&self.body) {
            Ok(envelope) => envelope,
            Err(_) if !self.status.is_success() => ApiResponseEnvelope::default(),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to decode API response JSON with HTTP {}", self.status));
            },
        };

        if !envelope.success {
            return Err(ApiResponseError::from_envelope(envelope, self.status).into());
        }

        drop(self);

        serde_json::from_value(envelope.data.unwrap_or_default()).context("failed to decode API response data")
    }

    /// Uses the HTTP status alone to decide success, even for a body containing an API envelope.
    pub fn error_for_status(self) -> anyhow::Result<Self> {
        if self.status.is_success() {
            return Ok(self);
        }

        let envelope = serde_json::from_slice(&self.body).unwrap_or_default();
        Err(ApiResponseError::from_envelope(envelope, self.status).into())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        net::SocketAddr,
    };

    use tokio::{
        io::{
            AsyncBufReadExt,
            AsyncReadExt,
            AsyncWriteExt,
        },
        net::TcpListener,
    };

    use super::*;

    fn api_response_error(error: &anyhow::Error) -> &ApiResponseError {
        error.downcast_ref::<ApiResponseError>().unwrap()
    }

    // Pins proxy settings so HTTP_PROXY in the environment cannot divert loopback requests.
    fn local_client(address: SocketAddr) -> ApiClient {
        ApiClient::from_client_builder(&format!("http://{address}/"), Client::builder().no_proxy()).unwrap()
    }

    fn http_response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut response = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len()).into_bytes();
        for (name, value) in headers {
            write!(response, "{name}: {value}\r\n").unwrap();
        }

        response.extend_from_slice(b"Connection: close\r\n\r\n");
        response.extend_from_slice(body);
        response
    }

    async fn serve_once<T>(
        response: Vec<u8>,
        method: &Method,
        expected_json: Option<&[u8]>,
        request: impl AsyncFnOnce(&ApiClient) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = local_client(address);
        let request = request(&client);
        tokio::pin!(request);

        let receive = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = tokio::io::BufReader::new(stream);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
            }

            let mut request_line = headers.lines().next().unwrap().split_whitespace();
            assert_eq!(request_line.next(), Some(method.as_str()));
            assert_eq!(request_line.next(), Some("/"));
            let header = |name: &str| {
                headers
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.trim())
            };

            let content_type =
                header("content-type").map(|value| value.split(';').next().unwrap().trim().to_ascii_lowercase());

            assert_eq!(content_type.as_deref(), expected_json.map(|_| "application/json"));
            let expected_body = expected_json.unwrap_or_default();
            let length = header("content-length").map_or(0, |value| value.parse::<usize>().unwrap());
            assert_eq!(length, expected_body.len());
            let mut body = vec![0; length];
            reader.read_exact(&mut body).await.unwrap();
            assert_eq!(body, expected_body);
            reader.into_inner()
        };

        let mut stream = tokio::select! {
            stream = receive => stream,
            result = &mut request => panic!("client finished before the test server received a request: {:?}", result.err()),
        };

        let respond = async move { stream.write_all(&response).await.unwrap() };
        let ((), result) = tokio::join!(respond, request);
        result
    }

    async fn get_response<T: DeserializeOwned>(response: Vec<u8>) -> anyhow::Result<T> {
        serve_once(response, &Method::GET, None, async |client| client.get("").await).await
    }

    async fn get_raw_response(response: Vec<u8>, limit: Option<usize>) -> anyhow::Result<RawApiResponse> {
        serve_once(response, &Method::GET, None, async |client| {
            let request = client.build_request(Method::GET, "")?;
            match limit {
                Some(limit) => client.request_raw_with_max_response_body_bytes(request, limit).await,
                None => client.request_raw(request).await,
            }
        })
        .await
    }

    #[test]
    fn resolves_request_paths_against_http_and_https_base_urls() {
        for scheme in ["http", "https"] {
            let client = ApiClient::new(&format!("{scheme}://example.test/api/")).unwrap();
            let request = client.build_request(Method::GET, "items").unwrap().build().unwrap();
            assert_eq!(request.url().as_str(), format!("{scheme}://example.test/api/items"));
        }
    }

    #[test]
    fn rejects_non_http_base_url() {
        for (url, expected) in [
            ("ftp://example.test", "API base URL must use HTTP or HTTPS"),
            ("", "invalid API base URL"),
        ] {
            assert_eq!(ApiClient::new(url).unwrap_err().to_string(), expected);
        }
    }

    #[tokio::test]
    async fn post_and_patch_send_optional_json() {
        for method in [Method::POST, Method::PATCH] {
            for (data, body) in [(None, None), (Some(&"device"), Some(br#""device""#.as_slice()))] {
                let response = http_response("200 OK", &[], br#"{"data":7,"success":true}"#);
                let value: u8 = serve_once(response, &method, body, async |client| {
                    if method == Method::POST {
                        client.post("", data).await
                    } else {
                        client.patch("", data).await
                    }
                })
                .await
                .unwrap();

                assert_eq!(value, 7);
            }
        }
    }

    #[tokio::test]
    async fn does_not_follow_redirects() {
        let body = br#"{"success":false}"#;
        let response = http_response("302 Found", &[("Location", "http://127.0.0.1:9/redirected")], body);

        let error = get_response::<serde_json::Value>(response).await.unwrap_err();

        assert_eq!(api_response_error(&error).status, StatusCode::FOUND);
    }

    #[tokio::test]
    async fn returns_successful_api_envelope_data_regardless_of_http_status() {
        let body = br#"{"data":42,"success":true}"#;
        let response = http_response("400 Bad Request", &[], body);

        assert_eq!(get_response::<u8>(response).await.unwrap(), 42);
    }

    #[tokio::test]
    async fn decodes_missing_response_data_as_null() {
        let success_response = || http_response("200 OK", &[], br#"{"success":true}"#);

        assert_eq!(get_response::<Option<u8>>(success_response()).await.unwrap(), None);
        let error = get_response::<u8>(success_response()).await.unwrap_err();
        assert_eq!(error.to_string(), "failed to decode API response data");
        assert!(error.downcast_ref::<serde_json::Error>().unwrap().is_data());
    }

    #[tokio::test]
    async fn returns_failed_api_envelope_as_api_response_error() {
        let body = br#"{"errorCode":"notFound","errorData":{"field":"name"},"message":"missing","requestId":"abc","success":false}"#;
        let response = http_response("404 Not Found", &[], body);

        let error = get_response::<u8>(response).await.unwrap_err();
        let api_response_error = api_response_error(&error);

        assert_eq!(api_response_error.status, StatusCode::NOT_FOUND);
        assert_eq!(api_response_error.error_code.as_deref(), Some("notFound"));
        assert_eq!(
            api_response_error.error_data,
            Some(serde_json::json!({ "field": "name" }))
        );

        assert_eq!(api_response_error.message.as_deref(), Some("missing"));
        assert_eq!(api_response_error.request_id.as_deref(), Some("abc"));
        assert_eq!(
            error.to_string(),
            "API request failed with HTTP 404 Not Found (notFound): missing [request ID: abc]"
        );

        assert!(ApiResponseError::has_error_code(&error, "notFound"));
        assert!(!ApiResponseError::has_error_code(&error, "forbidden"));
        assert!(ApiResponseError::is_client_error(&error));
    }

    #[tokio::test]
    async fn returns_non_envelope_error_status_as_api_response_error() {
        let response = http_response("502 Bad Gateway", &[], b"<html>bad gateway</html>");

        let error = get_response::<u8>(response).await.unwrap_err();
        let api_response_error = api_response_error(&error);

        assert_eq!(api_response_error.status, StatusCode::BAD_GATEWAY);
        assert!(api_response_error.error_code.is_none());
        assert_eq!(error.to_string(), "API request failed with HTTP 502 Bad Gateway");
        assert!(!ApiResponseError::is_client_error(&error));
    }

    #[tokio::test]
    async fn returns_decode_error_for_non_envelope_success_status() {
        let response = http_response("200 OK", &[], b"not json");

        let error = get_response::<u8>(response).await.unwrap_err();

        assert!(error.downcast_ref::<serde_json::Error>().unwrap().is_syntax());
        assert!(!ApiResponseError::is_client_error(&error));
        assert_eq!(error.to_string(), "failed to decode API response JSON with HTTP 200 OK");
    }

    #[tokio::test]
    async fn returns_bounded_raw_response_with_metadata() {
        let body = b"artifact";
        let response = http_response("206 Partial Content", &[("X-Artifact-Version", "7")], body);

        let response = get_raw_response(response, None)
            .await
            .unwrap()
            .error_for_status()
            .unwrap();

        assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers.get("x-artifact-version").unwrap(), "7");
        assert_eq!(response.body, body);
    }

    #[tokio::test]
    async fn raw_response_error_for_status_reads_failed_envelope() {
        for (status, body, expected_status, expected_error_code) in [
            (
                "404 Not Found",
                br#"{"errorCode":"notFound","message":"missing","success":false}"#.as_slice(),
                StatusCode::NOT_FOUND,
                Some("notFound"),
            ),
            (
                "502 Bad Gateway",
                b"<html>bad gateway</html>",
                StatusCode::BAD_GATEWAY,
                None,
            ),
        ] {
            let error = get_raw_response(http_response(status, &[], body), None)
                .await
                .unwrap()
                .error_for_status()
                .unwrap_err();

            let api_response_error = api_response_error(&error);
            assert_eq!(api_response_error.status, expected_status);
            assert_eq!(api_response_error.error_code.as_deref(), expected_error_code);
        }
    }

    #[tokio::test]
    async fn reports_a_connection_closed_before_the_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = local_client(address);

        let close = async { drop(listener.accept().await.unwrap()) };
        let ((), result) = tokio::join!(close, client.get::<u8>("items"));
        let error = result.unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("failed to send API request GET http://{address}/items")
        );

        assert!(error.downcast_ref::<reqwest::Error>().unwrap().is_request());
    }

    #[tokio::test]
    async fn rejects_oversized_responses() {
        for (response, expected) in [
            (
                b"HTTP/1.1 200 OK\r\nContent-Length: 17\r\n\r\n".as_slice(),
                "API response Content-Length 17 exceeds maximum of 16 bytes for GET ",
            ),
            (
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\n12345678\r\n9\r\n123456789\r\n0\r\n\r\n",
                "API response body exceeds maximum of 16 bytes for GET ",
            ),
        ] {
            let raw_error = get_raw_response(response.to_vec(), Some(16)).await.unwrap_err();
            let typed_error = serve_once(response.to_vec(), &Method::GET, None, async |client| {
                let request = client.build_request(Method::GET, "")?;
                client.request_with_max_response_body_bytes::<u8>(request, 16).await
            })
            .await
            .unwrap_err();

            for error in [raw_error, typed_error] {
                assert!(error.to_string().starts_with(expected), "{error}");
            }
        }
    }

    #[tokio::test]
    async fn accepts_response_bodies_at_the_limit() {
        for body in [b"".as_slice(), b"x"] {
            let response = get_raw_response(http_response("200 OK", &[], body), Some(body.len()))
                .await
                .unwrap();

            assert_eq!(response.body, body);
        }
    }

    #[tokio::test]
    async fn rejects_a_truncated_response_body() {
        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nx".to_vec();
        let error = get_raw_response(response, None).await.unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("failed to read API response body for GET ")
        );

        assert!(error.downcast_ref::<reqwest::Error>().unwrap().is_decode());
    }
}
