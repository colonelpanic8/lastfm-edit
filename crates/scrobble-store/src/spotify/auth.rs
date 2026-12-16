use super::{api::check_status, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use uuid::Uuid;

pub(super) const DEFAULT_PORT: u16 = 43821;
const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";

#[derive(Deserialize)]
pub(super) struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
}

pub(super) async fn authorize(
    client: &Client,
    client_id: &str,
    port: u16,
    show: impl FnOnce(String),
) -> Result<Tokens> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let redirect_uri = format!(
        "http://127.0.0.1:{}/callback",
        listener.local_addr()?.port()
    );
    let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = Uuid::new_v4().to_string();
    let mut url = Url::parse("https://accounts.spotify.com/authorize")?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", client_id),
        ("response_type", "code"),
        ("redirect_uri", &redirect_uri),
        (
            "scope",
            "playlist-modify-private playlist-read-private user-library-read",
        ),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
        ("state", &state),
    ]);
    show(url.to_string());
    let code = timeout(Duration::from_secs(300), wait_for_code(listener, &state))
        .await
        .map_err(|_| "Spotify login timed out")??;
    exchange(
        client,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect_uri),
            ("code", &code),
        ],
    )
    .await
}

pub(super) async fn refresh(client: &Client, client_id: &str, token: &str) -> Result<Tokens> {
    exchange(
        client,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", token),
        ],
    )
    .await
}

async fn exchange(client: &Client, fields: &[(&str, &str)]) -> Result<Tokens> {
    let response = client
        .post(TOKEN_URL)
        .form(fields)
        .send()
        .await
        .map_err(|error| format!("Spotify authorization: {}", error.without_url()))?;
    if response.status() == StatusCode::BAD_REQUEST {
        #[derive(Deserialize)]
        struct Rejection {
            error: String,
        }
        if response
            .json::<Rejection>()
            .await
            .is_ok_and(|error| error.error == "invalid_grant")
        {
            return Err("Spotify authorization expired or was revoked. Run `scrobble-store spotify login` again.".into());
        }
        return Err("Spotify rejected the authorization request (HTTP 400). Check the Client ID and redirect URI.".into());
    }
    let response = check_status(response, "authorization")?;
    response
        .json()
        .await
        .map_err(|_| "Spotify returned an invalid token response".into())
}

async fn wait_for_code(listener: TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        if let Ok(Ok(Some(code))) =
            timeout(Duration::from_secs(3), callback(&mut stream, state)).await
        {
            return code.ok_or_else(|| "Spotify authorization was denied".into());
        }
    }
}

async fn callback(stream: &mut TcpStream, state: &str) -> io::Result<Option<Option<String>>> {
    let mut reader = BufReader::new(&mut *stream).take(8192);
    let mut first_line = String::new();
    reader.read_line(&mut first_line).await?;
    let code = callback_code(&first_line, state);
    let (status, message) = match &code {
        Some(Some(_)) => (
            "200 OK",
            "Authorization received. Check the terminal for the result.",
        ),
        Some(None) => ("400 Bad Request", "Authorization was denied."),
        None => ("400 Bad Request", "Invalid Spotify authorization callback."),
    };
    let body = format!("HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{message}", message.len());
    stream.write_all(body.as_bytes()).await?;
    Ok(code)
}

pub(super) fn callback_code(first_line: &str, state: &str) -> Option<Option<String>> {
    let mut parts = first_line.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let path = parts.next()?;
    if !path.starts_with("/callback?") {
        return None;
    }
    let url = Url::parse(&format!("http://127.0.0.1{path}")).ok()?;
    let mut query = url.query_pairs();
    if !query.any(|(key, value)| key == "state" && value == state) {
        return None;
    }
    Some(
        url.query_pairs()
            .find(|(key, value)| key == "code" && !value.is_empty())
            .map(|(_, value)| value.into_owned()),
    )
}
