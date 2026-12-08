//! Chamadas REST ao Supabase (PostgREST) para salas e membros.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::config::Config;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Room {
    pub id: String,
    pub name: String,
    pub owner_id: String,
    pub invite_token: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Member {
    pub room_id: String,
    pub user_id: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Clone)]
pub struct Api {
    cfg: Config,
    http: reqwest::Client,
    token: String,
}

impl Api {
    pub fn new(cfg: Config, access_token: String) -> Self {
        Self {
            cfg,
            http: reqwest::Client::new(),
            token: access_token,
        }
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}/rest/v1/{path}", self.cfg.supabase_url))
            .header("apikey", &self.cfg.anon_key)
            .bearer_auth(&self.token)
    }

    async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let msg = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_string))
            .unwrap_or(text);
        bail!("{msg} ({status})")
    }

    pub async fn list_rooms(&self) -> Result<Vec<Room>> {
        let r = self
            .req(
                reqwest::Method::GET,
                "share_rooms?select=*&order=created_at.asc",
            )
            .send()
            .await?;
        Ok(Self::check(r).await?.json().await?)
    }

    pub async fn create_room(&self, name: &str) -> Result<Room> {
        let r = self
            .req(reqwest::Method::POST, "rpc/share_create_room")
            .json(&serde_json::json!({ "p_name": name }))
            .send()
            .await?;
        Ok(Self::check(r).await?.json().await?)
    }

    pub async fn join_room(&self, token: &str) -> Result<Room> {
        let r = self
            .req(reqwest::Method::POST, "rpc/share_join_room")
            .json(&serde_json::json!({ "p_token": token.trim() }))
            .send()
            .await?;
        Ok(Self::check(r).await?.json().await?)
    }

    pub async fn regenerate_token(&self, room_id: &str) -> Result<String> {
        let r = self
            .req(reqwest::Method::POST, "rpc/share_regenerate_token")
            .json(&serde_json::json!({ "p_room": room_id }))
            .send()
            .await?;
        Ok(Self::check(r).await?.json().await?)
    }

    pub async fn delete_room(&self, room_id: &str) -> Result<()> {
        let r = self
            .req(
                reqwest::Method::DELETE,
                &format!("share_rooms?id=eq.{room_id}"),
            )
            .send()
            .await?;
        Self::check(r).await?;
        Ok(())
    }

    pub async fn leave_room(&self, room_id: &str, user_id: &str) -> Result<()> {
        let r = self
            .req(
                reqwest::Method::DELETE,
                &format!("share_room_members?room_id=eq.{room_id}&user_id=eq.{user_id}"),
            )
            .send()
            .await?;
        Self::check(r).await?;
        Ok(())
    }

    pub async fn members(&self, room_id: &str) -> Result<Vec<Member>> {
        let r = self
            .req(
                reqwest::Method::GET,
                &format!("share_room_members?room_id=eq.{room_id}&select=*&order=joined_at.asc"),
            )
            .send()
            .await?;
        Ok(Self::check(r).await?.json().await?)
    }
}
