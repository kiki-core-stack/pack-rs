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
#[derive(Debug)]
pub struct ApiClient {
    base_url: Url,
    client: Client,
}

impl ApiClient {
    /// Creates a client for an API origin (e.g. `http://127.0.0.1:8080`); request paths are absolute, such as
    /// `/api/services/...`.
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

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
        self.request_json::<(), T>(Method::GET, path, None).await
    }

    pub async fn patch<D: Serialize, T: DeserializeOwned>(&self, path: &str, data: Option<&D>) -> anyhow::Result<T> {
        self.request_json(Method::PATCH, path, data).await
    }

    pub async fn post<D: Serialize, T: DeserializeOwned>(&self, path: &str, data: Option<&D>) -> anyhow::Result<T> {
        self.request_json(Method::POST, path, data).await
    }

    /// Sends the request and returns the response envelope `data`.
    ///
    /// A failed envelope, or a non-success HTTP status whose body is not an envelope, returns an
    /// [`ApiResponseError`] that callers can reach with `anyhow::Error::downcast_ref`.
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
        let base_url = Url::parse(base_url).context("invalid API base URL")?;
        ensure!(
            matches!(base_url.scheme(), "http" | "https"),
            "API base URL must use HTTP or HTTPS"
        );

        let client = Client::builder()
            .default_headers(default_headers)
            .pool_idle_timeout(CONNECTION_POOL_IDLE_TIMEOUT)
            .redirect(Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()?;

        Ok(Self { base_url, client })
    }
}

/// The API envelope: `{ success: true, data? }` or
/// `{ success: false, errorCode, errorData?, message, requestId? }`.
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

/// A failed API response, either a `success: false` envelope or a non-success HTTP status whose body is not an
/// envelope (e.g. a proxy error page), in which case every field except `status` is `None`.
#[derive(Debug)]
pub struct ApiResponseError {
    /// Error code to branch on, e.g. `notFound`.
    pub error_code: Option<String>,

    /// Structured details of the error, e.g. the issues of `validationFailed`.
    pub error_data: Option<serde_json::Value>,

    /// Message localized by the server from the request's `accept-language`; for logs and display only.
    pub message: Option<String>,

    /// Server-side request ID for correlating logs.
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

    /// Returns whether `error` is a failed API response with the given error code.
    #[must_use]
    pub fn has_error_code(error: &anyhow::Error, error_code: &str) -> bool {
        error
            .downcast_ref::<Self>()
            .is_some_and(|error| error.error_code.as_deref() == Some(error_code))
    }

    /// Returns whether `error` is a failed API response with a 4xx status, meaning the server rejected the
    /// request rather than failing transiently.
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
        // A non-envelope body with an error status still reports that status as a failed response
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

        // Missing data decodes as null so `()` and `Option<_>` accept data-less success responses
        serde_json::from_value(envelope.data.unwrap_or_default()).context("failed to decode API response data")
    }

    /// Returns the response when its HTTP status is a success; otherwise an [`ApiResponseError`] read from the
    /// body's envelope (only `status` is set when the body is not one).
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
    use std::io::Write;

    use tokio::{
        io::{
            AsyncReadExt,
            AsyncWriteExt,
        },
        net::TcpListener,
    };

    use super::*;

    fn api_response_error(error: &anyhow::Error) -> &ApiResponseError {
        error.downcast_ref::<ApiResponseError>().unwrap()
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
        request: impl AsyncFnOnce(&ApiClient) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = ApiClient::new(&format!("http://{address}/")).unwrap();
        let request = request(&client);
        tokio::pin!(request);

        let receive = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            assert!(stream.read(&mut buffer).await.unwrap() > 0);
            stream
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
        serve_once(response, async |client| client.get("").await).await
    }

    async fn get_raw_response(response: Vec<u8>, limit: Option<usize>) -> anyhow::Result<RawApiResponse> {
        serve_once(response, async |client| {
            let request = client.build_request(Method::GET, "")?;
            match limit {
                Some(limit) => client.request_raw_with_max_response_body_bytes(request, limit).await,
                None => client.request_raw(request).await,
            }
        })
        .await
    }

    #[test]
    fn accepts_http_and_https_base_urls() {
        ApiClient::new("http://example.test").unwrap();
        ApiClient::new("https://example.test").unwrap();
    }

    #[test]
    fn rejects_non_http_base_url() {
        assert!(ApiClient::new("ftp://example.test").is_err());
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
    async fn accepts_data_less_success_only_for_unit_or_option() {
        let success_response = || http_response("200 OK", &[], br#"{"success":true}"#);

        get_response::<()>(success_response()).await.unwrap();
        assert_eq!(get_response::<Option<u8>>(success_response()).await.unwrap(), None);
        let error = get_response::<u8>(success_response()).await.unwrap_err();
        assert!(error.downcast_ref::<ApiResponseError>().is_none());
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
        assert!(ApiResponseError::has_error_code(&error, "notFound"));
        assert!(ApiResponseError::is_client_error(&error));
    }

    #[tokio::test]
    async fn returns_non_envelope_error_status_as_api_response_error() {
        let response = http_response("502 Bad Gateway", &[], b"<html>bad gateway</html>");

        let error = get_response::<u8>(response).await.unwrap_err();
        let api_response_error = api_response_error(&error);

        assert_eq!(api_response_error.status, StatusCode::BAD_GATEWAY);
        assert!(api_response_error.error_code.is_none());
        assert!(!ApiResponseError::is_client_error(&error));
    }

    #[tokio::test]
    async fn returns_decode_error_for_non_envelope_success_status() {
        let response = http_response("200 OK", &[], b"not json");

        let error = get_response::<u8>(response).await.unwrap_err();

        assert!(error.downcast_ref::<ApiResponseError>().is_none());
        assert!(!ApiResponseError::is_client_error(&error));
        assert!(error.to_string().contains("failed to decode API response JSON"));
    }

    #[tokio::test]
    async fn returns_bounded_raw_response_with_metadata() {
        let body = b"artifact";
        let response = http_response("206 Partial Content", &[("X-Artifact-Version", "7")], body);

        let response = get_raw_response(response, None).await.unwrap();

        assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers.get("x-artifact-version").unwrap(), "7");
        assert_eq!(response.body, body);
    }

    #[tokio::test]
    async fn raw_response_error_for_status_reads_failed_envelope() {
        let body = br#"{"errorCode":"notFound","message":"missing","success":false}"#;
        let response = http_response("404 Not Found", &[], body);

        let error = get_raw_response(response, None)
            .await
            .unwrap()
            .error_for_status()
            .unwrap_err();

        assert_eq!(api_response_error(&error).status, StatusCode::NOT_FOUND);
        assert!(ApiResponseError::has_error_code(&error, "notFound"));
    }

    #[tokio::test]
    async fn rejects_oversized_content_length() {
        const MAX_RESPONSE_BODY_BYTES: usize = 16;

        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 17\r\nConnection: close\r\n\r\n".to_vec();
        let error = get_raw_response(response, Some(MAX_RESPONSE_BODY_BYTES))
            .await
            .expect_err("oversized Content-Length was accepted");

        assert!(error.to_string().contains("Content-Length"));
    }

    #[tokio::test]
    async fn rejects_oversized_chunked_response() {
        const MAX_RESPONSE_BODY_BYTES: usize = 16;

        let oversized_body = vec![b'a'; MAX_RESPONSE_BODY_BYTES + 1];
        let mut response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        write!(response, "{:X}\r\n", oversized_body.len()).unwrap();
        response.extend_from_slice(&oversized_body);
        response.extend_from_slice(b"\r\n0\r\n\r\n");
        let error = get_raw_response(response, Some(MAX_RESPONSE_BODY_BYTES))
            .await
            .expect_err("oversized response was accepted");

        assert!(error.to_string().contains("exceeds maximum"));
    }
}
