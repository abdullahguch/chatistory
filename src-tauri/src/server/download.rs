use std::net::IpAddr;
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, LOCATION};
use reqwest::{StatusCode, Url};

use crate::error::{ChatistoryError, Result};
use crate::ingest::AssetType;

const MAX_REDIRECTS: usize = 5;
const MAX_RETRIES: usize = 2;
const RETRY_DELAYS_MS: [u64; MAX_RETRIES] = [300, 900];
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15);

pub struct DownloadedAsset {
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
}

/// Bounded, SSRF-safe HTTP downloader for ephemeral provider media URLs.
pub struct AssetDownloader {
    client: reqwest::Client,
    max_bytes: usize,
    allow_loopback: bool,
}

impl AssetDownloader {
    pub fn new(max_bytes: usize) -> Result<Self> {
        Self::build(max_bytes, false)
    }

    /// Test helper that permits downloading from loopback (`127.0.0.1` / `::1`)
    /// mock servers while still blocking private/link-local/metadata ranges.
    pub fn new_for_testing(max_bytes: usize) -> Result<Self> {
        Self::build(max_bytes, true)
    }

    fn build(max_bytes: usize, allow_loopback: bool) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(DOWNLOAD_TIMEOUT)
            .connect_timeout(Duration::from_secs(8))
            // Follow redirects manually so every hop is re-validated against SSRF rules.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!("Chatistory/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| {
                ChatistoryError::Other(format!("could not build the asset HTTP client: {error}"))
            })?;

        Ok(Self {
            client,
            max_bytes,
            allow_loopback,
        })
    }

    pub async fn download(&self, url: &str) -> Result<DownloadedAsset> {
        self.download_with_expected_type(url, None).await
    }

    pub async fn download_with_expected_type(
        &self,
        url: &str,
        expected_type: Option<AssetType>,
    ) -> Result<DownloadedAsset> {
        let mut last_error = None;

        for attempt in 0..=MAX_RETRIES {
            match self.download_once(url, expected_type).await {
                Ok(asset) => return Ok(asset),
                Err((err, retryable)) => {
                    if !retryable || attempt == MAX_RETRIES {
                        return Err(err);
                    }
                    last_error = Some(err);
                    let delay_ms = RETRY_DELAYS_MS.get(attempt).copied().unwrap_or(1_200);
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
            }
        }

        Err(last_error.unwrap_or_else(|| download_error("download failed")))
    }

    async fn download_once(
        &self,
        initial_url: &str,
        expected_type: Option<AssetType>,
    ) -> std::result::Result<DownloadedAsset, (ChatistoryError, bool)> {
        let mut current = parse_download_url(initial_url).map_err(|err| (err, false))?;

        for hop in 0..=MAX_REDIRECTS {
            validate_resolved_host(&current, self.allow_loopback)
                .await
                .map_err(|err| (err, false))?;

            let response = match self.client.get(current.clone()).send().await {
                Ok(response) => response,
                Err(error) => {
                    let retryable = error.is_timeout() || error.is_connect() || error.is_request();
                    return Err((download_error(error.to_string()), retryable));
                }
            };

            let status = response.status();
            if status.is_redirection() {
                if hop == MAX_REDIRECTS {
                    return Err((download_error("too many redirects"), false));
                }
                let Some(location) = response.headers().get(LOCATION) else {
                    return Err((
                        download_error(format!("redirect {status} missing Location header")),
                        false,
                    ));
                };
                let location_str = location
                    .to_str()
                    .map_err(|_| (download_error("invalid redirect Location header"), false))?;
                current = current.join(location_str).map_err(|error| {
                    (
                        download_error(format!("invalid redirect URL: {error}")),
                        false,
                    )
                })?;
                current = parse_download_url(current.as_str()).map_err(|err| (err, false))?;
                continue;
            }

            if !status.is_success() {
                let retryable = status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
                return Err((
                    download_error(format!("HTTP status {status} for {current}")),
                    retryable,
                ));
            }

            if let Some(length) = response.content_length() {
                if length > self.max_bytes as u64 {
                    return Err((
                        download_error(format!(
                            "asset is {length} bytes, above the {} byte limit",
                            self.max_bytes
                        )),
                        false,
                    ));
                }
            }

            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);

            if let (Some(expected), Some(ref raw_ct)) = (expected_type, &content_type) {
                let essence = raw_ct
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                if matches!(
                    expected,
                    AssetType::Image | AssetType::Audio | AssetType::Video
                ) && (essence == "text/html" || essence == "application/xhtml+xml")
                {
                    return Err((
                        download_error(format!(
                            "refused {essence} response for expected {expected:?} asset"
                        )),
                        false,
                    ));
                }
            }

            let mut bytes = Vec::new();
            let mut response = response;

            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| (download_error(error.to_string()), error.is_timeout()))?
            {
                if bytes.len().saturating_add(chunk.len()) > self.max_bytes {
                    return Err((
                        download_error(format!("asset exceeds the {} byte limit", self.max_bytes)),
                        false,
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }

            return Ok(DownloadedAsset {
                bytes,
                content_type,
            });
        }

        Err((download_error("too many redirects"), false))
    }
}

fn parse_download_url(url: &str) -> Result<Url> {
    let url = Url::parse(url.trim())
        .map_err(|error| ChatistoryError::InvalidPayload(format!("invalid asset URL: {error}")))?;

    if !matches!(url.scheme(), "http" | "https") {
        return Err(ChatistoryError::InvalidPayload(
            "asset URLs must use http or https".to_string(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ChatistoryError::InvalidPayload(
            "asset URLs must not contain credentials".to_string(),
        ));
    }
    if url.host_str().is_none() {
        return Err(ChatistoryError::InvalidPayload(
            "asset URL must include a host".to_string(),
        ));
    }

    Ok(url)
}

async fn validate_resolved_host(url: &Url, allow_loopback: bool) -> Result<()> {
    let host = url.host_str().ok_or_else(|| {
        ChatistoryError::InvalidPayload("asset URL must include a host".to_string())
    })?;

    // Check literal IP hosts directly (also avoids DNS lookup for IP literals).
    let stripped = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = stripped.parse::<IpAddr>() {
        if is_forbidden_ip(ip, allow_loopback) {
            return Err(ChatistoryError::InvalidPayload(format!(
                "refusing to download asset from restricted IP {ip}"
            )));
        }
        return Ok(());
    }

    if !allow_loopback && host.eq_ignore_ascii_case("localhost") {
        return Err(ChatistoryError::InvalidPayload(
            "refusing to download asset from localhost".to_string(),
        ));
    }

    let port = url.port_or_known_default().unwrap_or(443);
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|error| download_error(format!("could not resolve host {host}: {error}")))?;

    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if is_forbidden_ip(addr.ip(), allow_loopback) {
            return Err(ChatistoryError::InvalidPayload(format!(
                "refusing to download asset from restricted IP {}",
                addr.ip()
            )));
        }
    }

    if !saw_any {
        return Err(download_error(format!(
            "host {host} resolved to no addresses"
        )));
    }

    Ok(())
}

pub(crate) fn is_forbidden_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            if v4.is_loopback() {
                return !allow_loopback;
            }
            v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_unspecified()
                // CGNAT 100.64.0.0/10
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_forbidden_ip(IpAddr::V4(mapped), allow_loopback);
            }
            if v6.is_loopback() {
                return !allow_loopback;
            }
            let first = v6.segments()[0];
            v6.is_unspecified()
                || v6.is_multicast()
                // Unique local fc00::/7
                || (first & 0xfe00) == 0xfc00
                // Link-local fe80::/10
                || (first & 0xffc0) == 0xfe80
        }
    }
}

fn download_error(message: impl Into<String>) -> ChatistoryError {
    ChatistoryError::Other(format!("asset download failed: {}", message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_http_urls_without_credentials() {
        assert!(parse_download_url("https://example.test/image.png").is_ok());
        assert!(parse_download_url("http://example.test/image.png").is_ok());
        assert!(parse_download_url("file:///etc/passwd").is_err());
        assert!(parse_download_url("https://user:pass@example.test/image.png").is_err());
        assert!(parse_download_url("not a url").is_err());
    }

    #[test]
    fn blocks_restricted_ip_ranges() {
        assert!(is_forbidden_ip("127.0.0.1".parse().unwrap(), false));
        assert!(!is_forbidden_ip("127.0.0.1".parse().unwrap(), true));
        assert!(is_forbidden_ip("::1".parse().unwrap(), false));
        assert!(!is_forbidden_ip("::1".parse().unwrap(), true));
        assert!(is_forbidden_ip("10.0.0.1".parse().unwrap(), true));
        assert!(is_forbidden_ip("172.16.0.5".parse().unwrap(), true));
        assert!(is_forbidden_ip("192.168.1.10".parse().unwrap(), true));
        assert!(is_forbidden_ip("169.254.169.254".parse().unwrap(), true));
        assert!(is_forbidden_ip("100.64.0.1".parse().unwrap(), true));
        assert!(is_forbidden_ip("0.0.0.0".parse().unwrap(), true));
        assert!(is_forbidden_ip("fc00::1".parse().unwrap(), true));
        assert!(is_forbidden_ip("fe80::1".parse().unwrap(), true));
        assert!(is_forbidden_ip("::ffff:127.0.0.1".parse().unwrap(), false));
        assert!(!is_forbidden_ip("93.184.216.34".parse().unwrap(), false));
    }
}
