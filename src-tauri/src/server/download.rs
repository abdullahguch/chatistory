use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use reqwest::Url;

use crate::error::{ChatistoryError, Result};

pub struct DownloadedAsset {
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
}

/// Bounded HTTP downloader for ephemeral provider media URLs.
pub struct AssetDownloader {
    client: reqwest::Client,
    max_bytes: usize,
}

impl AssetDownloader {
    pub fn new(max_bytes: usize) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(5))
            .user_agent(format!("Chatistory/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| {
                ChatistoryError::Other(format!("could not build the asset HTTP client: {error}"))
            })?;

        Ok(Self { client, max_bytes })
    }

    pub async fn download(&self, url: &str) -> Result<DownloadedAsset> {
        let url = parse_download_url(url)?;

        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|error| download_error(error.to_string()))?
            .error_for_status()
            .map_err(|error| download_error(error.to_string()))?;

        if let Some(length) = response.content_length() {
            if length > self.max_bytes as u64 {
                return Err(download_error(format!(
                    "asset is {length} bytes, above the {} byte limit",
                    self.max_bytes
                )));
            }
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);

        let mut bytes = Vec::new();
        let mut response = response;

        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| download_error(error.to_string()))?
        {
            if bytes.len().saturating_add(chunk.len()) > self.max_bytes {
                return Err(download_error(format!(
                    "asset exceeds the {} byte limit",
                    self.max_bytes
                )));
            }
            bytes.extend_from_slice(&chunk);
        }

        Ok(DownloadedAsset {
            bytes,
            content_type,
        })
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

    Ok(url)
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
}
