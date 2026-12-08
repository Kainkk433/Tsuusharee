//! Configuração do projeto Supabase e da rede.
//!
//! Os valores podem ser sobrescritos por variáveis de ambiente
//! (TSUUSHARE_SUPABASE_URL, TSUUSHARE_SUPABASE_KEY, TSUUSHARE_TURN_URL,
//! TSUUSHARE_TURN_USER, TSUUSHARE_TURN_PASS).

pub const SUPABASE_URL: &str = "https://sfyjfoynnpecuzptzolm.supabase.co";
/// Chave pública (publishable/anon) — segura para ir no cliente; o RLS protege os dados.
pub const SUPABASE_ANON_KEY: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6InNmeWpmb3lubnBlY3V6cHR6b2xtIiwicm9sZSI6ImFub24iLCJpYXQiOjE3NzgzNjk5NDgsImV4cCI6MjA5Mzk0NTk0OH0.4jLeDJqvpCS9Mm4C-KhrzAzvqWKF1RvWkLsMZqc5KYU";

/// Porta local que recebe o retorno do login Google (precisa estar nas Redirect URLs do Supabase).
pub const OAUTH_CALLBACK_PORT: u16 = 47821;

pub const STUN_SERVERS: &[&str] = &[
    "stun:stun.l.google.com:19302",
    "stun:stun1.l.google.com:19302",
    "stun:stun.cloudflare.com:3478",
];

#[derive(Clone, Debug)]
pub struct Config {
    pub supabase_url: String,
    pub anon_key: String,
    pub turn: Option<TurnServer>,
}

#[derive(Clone, Debug)]
pub struct TurnServer {
    pub url: String,
    pub username: String,
    pub credential: String,
}

impl Config {
    pub fn load() -> Self {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let turn = env("TSUUSHARE_TURN_URL").map(|url| TurnServer {
            url,
            username: env("TSUUSHARE_TURN_USER").unwrap_or_default(),
            credential: env("TSUUSHARE_TURN_PASS").unwrap_or_default(),
        });
        Self {
            supabase_url: env("TSUUSHARE_SUPABASE_URL")
                .unwrap_or_else(|| SUPABASE_URL.to_string())
                .trim_end_matches('/')
                .to_string(),
            anon_key: env("TSUUSHARE_SUPABASE_KEY")
                .unwrap_or_else(|| SUPABASE_ANON_KEY.to_string()),
            turn,
        }
    }

    pub fn realtime_url(&self) -> String {
        let ws = self
            .supabase_url
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        format!(
            "{ws}/realtime/v1/websocket?apikey={}&vsn=1.0.0",
            self.anon_key
        )
    }

    pub fn redirect_uri() -> String {
        format!("http://127.0.0.1:{OAUTH_CALLBACK_PORT}/callback")
    }
}
