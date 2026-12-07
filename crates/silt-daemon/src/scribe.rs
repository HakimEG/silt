//! ElevenLabs' realtime speech to text (ADR 0168): a token that works once,
//! minted with the person's key, and the URL a browser opens with it. The
//! audio goes from the browser to Scribe; the daemon never sees it.

use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;

const API: &str = "https://api.elevenlabs.io";
/// Points Silt at another Scribe, such as the tests' stand-in.
const API_VARIABLE: &str = "SILT_ELEVENLABS_URL";
/// ElevenLabs' model for realtime dictation.
const MODEL: &str = "scribe_v3_live";
/// A little past a take's own five minutes, so the token never ends one.
const LONGEST_SESSION_SECS: u64 = 5 * 60 + 30;
const TIMEOUT: Duration = Duration::from_secs(15);

/// Where Scribe's API is.
pub(crate) fn api() -> String {
    std::env::var(API_VARIABLE)
        .ok()
        .map(|url| url.trim().trim_end_matches('/').to_owned())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| API.to_owned())
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum MintError {
    #[error("ElevenLabs refused the key: it may be mistyped, deleted, or without access to speech to text")]
    Refused,
    #[error("couldn't reach ElevenLabs: {0}")]
    Unreachable(String),
    #[error("ElevenLabs answered {status}: {body}")]
    Other { status: u16, body: String },
}

#[derive(Deserialize)]
struct Minted {
    token: String,
}

/// A single-use token for one realtime session, minted with `key`.
pub(crate) async fn mint(api: &str, key: &str) -> Result<String, MintError> {
    let client =
        reqwest::Client::builder().timeout(TIMEOUT).build().map_err(|error| MintError::Unreachable(error.to_string()))?;
    let answer = client
        .post(format!("{api}/v1/single-use-token/realtime_scribe"))
        .query(&[("max_session_duration_seconds", LONGEST_SESSION_SECS)])
        .header("xi-api-key", key)
        .send()
        .await
        .map_err(|error| MintError::Unreachable(error.without_url().to_string()))?;
    let status = answer.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(MintError::Refused);
    }
    if !status.is_success() {
        let body = answer.text().await.unwrap_or_default();
        return Err(MintError::Other { status: status.as_u16(), body: body.chars().take(200).collect() });
    }
    let minted: Minted = answer.json().await.map_err(|error| MintError::Unreachable(error.without_url().to_string()))?;
    Ok(minted.token)
}

/// The WebSocket a take opens with `token`: 16 kHz PCM in, transcripts
/// committed at each pause.
pub(crate) fn realtime_url(api: &str, token: &str, language: Option<&str>) -> Result<String, String> {
    let mut url = Url::parse(&format!("{api}/v1/speech-to-text/realtime")).map_err(|error| format!("{api}: {error}"))?;
    let scheme = if url.scheme() == "http" { "ws" } else { "wss" };
    url.set_scheme(scheme).map_err(|()| format!("{api} can't be reached over a WebSocket"))?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("model_id", MODEL);
        query.append_pair("audio_format", "pcm_16000");
        query.append_pair("commit_strategy", "vad");
        if let Some(language) = language {
            query.append_pair("language_code", language);
        }
        query.append_pair("token", token);
    }
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;

    use super::*;

    #[test]
    fn a_take_opens_scribe_live_at_16_khz_with_its_token() {
        assert_eq!(
            realtime_url(API, "sutkn_1", Some("da")).expect("a url"),
            "wss://api.elevenlabs.io/v1/speech-to-text/realtime?model_id=scribe_v3_live&audio_format=pcm_16000&commit_strategy=vad&language_code=da&token=sutkn_1"
        );
        assert_eq!(
            realtime_url("http://127.0.0.1:9", "a&b", None).expect("a url"),
            "ws://127.0.0.1:9/v1/speech-to-text/realtime?model_id=scribe_v3_live&audio_format=pcm_16000&commit_strategy=vad&token=a%26b"
        );
    }

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(async move { axum::serve(listener, router).await });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn a_token_is_minted_with_the_key_and_a_bad_key_is_refused() {
        let api = serve(Router::new().route(
            "/v1/single-use-token/realtime_scribe",
            post(|headers: HeaderMap| async move {
                match headers.get("xi-api-key").and_then(|key| key.to_str().ok()) {
                    Some("good") => (StatusCode::OK, r#"{"token":"sutkn_1"}"#),
                    _ => (StatusCode::UNAUTHORIZED, r#"{"detail":"invalid_api_key"}"#),
                }
            }),
        ))
        .await;
        assert_eq!(mint(&api, "good").await.expect("minted"), "sutkn_1");
        assert!(matches!(mint(&api, "bad").await, Err(MintError::Refused)));
        assert!(matches!(mint("http://127.0.0.1:9", "good").await, Err(MintError::Unreachable(_))));
    }
}
