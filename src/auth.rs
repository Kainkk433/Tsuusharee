//! Login com Google via Supabase Auth (OAuth + PKCE com servidor de callback local).

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{distributions::Alphanumeric, Rng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::config::{Config, OAUTH_CALLBACK_PORT};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub email: String,
    pub name: String,
    pub avatar_url: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix timestamp (segundos)
    pub expires_at: u64,
    pub user: User,
}

impl Session {
    pub fn needs_refresh(&self) -> bool {
        now_secs() + 300 >= self.expires_at
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn session_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("TsuuShare").join("session.json"))
}

pub fn load_saved() -> Option<Session> {
    let p = session_path()?;
    let data = std::fs::read(p).ok()?;
    serde_json::from_slice(&data).ok()
}

pub fn save(session: &Session) {
    if let Some(p) = session_path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec(session) {
            let _ = std::fs::write(p, json);
        }
    }
}

pub fn clear_saved() {
    if let Some(p) = session_path() {
        let _ = std::fs::remove_file(p);
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Abre o navegador no consentimento do Google e espera o retorno no servidor local.
pub async fn login_google(cfg: &Config) -> Result<Session> {
    let verifier: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(64)
        .map(char::from)
        .collect();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

    let listener = TcpListener::bind(("127.0.0.1", OAUTH_CALLBACK_PORT))
        .await
        .with_context(|| {
            format!("não consegui abrir a porta {OAUTH_CALLBACK_PORT} para o login")
        })?;

    let url = format!(
        "{}/auth/v1/authorize?provider=google&redirect_to={}&code_challenge={}&code_challenge_method=s256&prompt=select_account",
        cfg.supabase_url,
        percent_encode(&Config::redirect_uri()),
        challenge
    );
    open::that(&url).context("não consegui abrir o navegador")?;

    let code = tokio::time::timeout(Duration::from_secs(300), wait_for_code(listener))
        .await
        .map_err(|_| anyhow!("tempo de login esgotado"))??;

    exchange_code(cfg, &code, &verifier).await
}

async fn wait_for_code(listener: TcpListener) -> Result<String> {
    loop {
        let (mut sock, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let mut len = 0;
        loop {
            let n = sock.read(&mut buf[len..]).await?;
            if n == 0 {
                break;
            }
            len += n;
            if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") || len == buf.len() {
                break;
            }
        }
        let req = String::from_utf8_lossy(&buf[..len]);
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("");

        if !path.starts_with("/callback") {
            let _ = sock
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            continue;
        }

        let query = path.split_once('?').map(|x| x.1).unwrap_or("");
        let mut code = None;
        let mut error = None;
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "code" => code = Some(percent_decode(v)),
                    "error_description" => error = Some(percent_decode(v)),
                    "error" if error.is_none() => error = Some(percent_decode(v)),
                    _ => {}
                }
            }
        }

        let ok = code.is_some();
        let body = format!(
            "<!doctype html><html><head><meta charset=utf-8><title>TsuuShare</title></head>\
             <body style=\"background:#313338;color:#f2f3f5;font-family:Segoe UI,sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0\">\
             <div style=\"text-align:center\"><h2 style=\"color:{}\">{}</h2><p style=\"color:#b5bac1\">Pode fechar esta aba e voltar ao TsuuShare.</p></div></body></html>",
            if ok { "#23a559" } else { "#f23f43" },
            if ok { "Login concluído" } else { "Falha no login" }
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;

        if let Some(c) = code {
            return Ok(c);
        }
        bail!(error.unwrap_or_else(|| "login cancelado".into()));
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: Option<u64>,
    expires_at: Option<u64>,
    user: serde_json::Value,
}

fn parse_user(v: &serde_json::Value) -> User {
    let meta = &v["user_metadata"];
    let email = v["email"].as_str().unwrap_or_default().to_string();
    let name = meta["full_name"]
        .as_str()
        .or_else(|| meta["name"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| email.split('@').next().unwrap_or("Usuário").to_string());
    let avatar_url = meta["avatar_url"]
        .as_str()
        .or_else(|| meta["picture"].as_str())
        .map(str::to_string);
    User {
        id: v["id"].as_str().unwrap_or_default().to_string(),
        email,
        name,
        avatar_url,
    }
}

impl TokenResponse {
    fn into_session(self) -> Session {
        let expires_at = self
            .expires_at
            .unwrap_or_else(|| now_secs() + self.expires_in.unwrap_or(3600));
        Session {
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            expires_at,
            user: parse_user(&self.user),
        }
    }
}

async fn token_request(cfg: &Config, grant: &str, body: serde_json::Value) -> Result<Session> {
    let resp = reqwest::Client::new()
        .post(format!(
            "{}/auth/v1/token?grant_type={grant}",
            cfg.supabase_url
        ))
        .header("apikey", &cfg.anon_key)
        .json(&body)
        .send()
        .await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        bail!("auth {status}: {text}");
    }
    let tr: TokenResponse = resp.json().await?;
    let s = tr.into_session();
    save(&s);
    Ok(s)
}

async fn exchange_code(cfg: &Config, code: &str, verifier: &str) -> Result<Session> {
    token_request(
        cfg,
        "pkce",
        serde_json::json!({ "auth_code": code, "code_verifier": verifier }),
    )
    .await
}

pub async fn refresh(cfg: &Config, refresh_token: &str) -> Result<Session> {
    token_request(
        cfg,
        "refresh_token",
        serde_json::json!({ "refresh_token": refresh_token }),
    )
    .await
}

pub async fn logout(cfg: &Config, access_token: &str) {
    let _ = reqwest::Client::new()
        .post(format!("{}/auth/v1/logout", cfg.supabase_url))
        .header("apikey", &cfg.anon_key)
        .bearer_auth(access_token)
        .send()
        .await;
    clear_saved();
}
