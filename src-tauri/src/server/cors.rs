use axum::extract::Request;
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_MAX_AGE, ACCESS_CONTROL_REQUEST_METHOD, ORIGIN, VARY,
};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

const ALLOWED_HEADERS: &str =
    "authorization, content-type, x-chatistory-conversation-id, x-chatistory-token";
const PRIVATE_NETWORK_REQUEST: &str = "access-control-request-private-network";
const PRIVATE_NETWORK_ALLOW: &str = "access-control-allow-private-network";

/// Allow browser extensions and local development origins to call the bridge.
///
/// The bearer token is still required for every route; CORS only controls which
/// pages may read the response. Extension origins are allowed because their ID
/// is only known after installation.
pub(super) async fn allow_local_origins(request: Request, next: Next) -> Response {
    let origin = request
        .headers()
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let allowed = origin.as_deref().is_some_and(is_allowed_origin);
    let private_network = request
        .headers()
        .get(PRIVATE_NETWORK_REQUEST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));

    if request.method() == Method::OPTIONS
        && request
            .headers()
            .contains_key(ACCESS_CONTROL_REQUEST_METHOD)
    {
        let mut response = StatusCode::NO_CONTENT.into_response();
        if allowed {
            add_cors_headers(&mut response, origin.as_deref(), private_network);
        }
        return response;
    }

    let mut response = next.run(request).await;
    if allowed {
        add_cors_headers(&mut response, origin.as_deref(), private_network);
    }
    response
}

fn add_cors_headers(response: &mut Response, origin: Option<&str>, private_network: bool) {
    let Some(origin) = origin else {
        return;
    };
    let Ok(origin) = HeaderValue::from_str(origin) else {
        return;
    };

    let headers = response.headers_mut();
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(ALLOWED_HEADERS),
    );
    headers.insert(ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));

    if private_network {
        headers.insert(
            HeaderName::from_static(PRIVATE_NETWORK_ALLOW),
            HeaderValue::from_static("true"),
        );
    }
}

fn is_allowed_origin(origin: &str) -> bool {
    let origin = origin.to_ascii_lowercase();
    if origin.starts_with("chrome-extension://")
        || origin.starts_with("moz-extension://")
        || origin.starts_with("safari-web-extension://")
    {
        return true;
    }

    origin == "http://localhost"
        || origin.starts_with("http://localhost:")
        || origin == "http://127.0.0.1"
        || origin.starts_with("http://127.0.0.1:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_extension_and_loopback_origins() {
        assert!(is_allowed_origin("chrome-extension://abcdef"));
        assert!(is_allowed_origin("moz-extension://abcdef"));
        assert!(is_allowed_origin("http://127.0.0.1:1420"));
        assert!(is_allowed_origin("http://localhost:3000"));
        assert!(!is_allowed_origin("https://example.com"));
    }
}
