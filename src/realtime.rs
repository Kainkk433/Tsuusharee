//! Cliente mínimo do Supabase Realtime (protocolo Phoenix v1 JSON):
//! canal privado com Broadcast (sinalização WebRTC) e Presence (quem está online / ao vivo).

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::config::Config;

#[derive(Debug)]
pub enum RtEvent {
    Joined,
    JoinError(String),
    Broadcast { event: String, payload: Value },
    PresenceState(Value),
    PresenceDiff(Value),
    Closed(String),
}

#[derive(Clone)]
pub struct Channel {
    out: mpsc::UnboundedSender<String>,
    topic: Arc<str>,
    next_ref: Arc<AtomicU64>,
}

const JOIN_REF: &str = "1";

impl Channel {
    fn make_ref(&self) -> String {
        self.next_ref.fetch_add(1, Ordering::Relaxed).to_string()
    }

    fn push(&self, event: &str, payload: Value) {
        let msg = json!({
            "topic": &*self.topic,
            "event": event,
            "payload": payload,
            "ref": self.make_ref(),
            "join_ref": JOIN_REF,
        });
        let _ = self.out.send(msg.to_string());
    }

    pub fn broadcast(&self, event: &str, payload: Value) {
        self.push(
            "broadcast",
            json!({ "type": "broadcast", "event": event, "payload": payload }),
        );
    }

    pub fn track(&self, meta: Value) {
        self.push(
            "presence",
            json!({ "type": "presence", "event": "track", "payload": meta }),
        );
    }

    pub fn set_access_token(&self, token: &str) {
        self.push("access_token", json!({ "access_token": token }));
    }

    pub fn leave(&self) {
        self.push("phx_leave", json!({}));
    }
}

/// Conecta, entra no canal `room:<id>` (privado) e retorna o canal + receptor de eventos.
pub async fn join(
    cfg: &Config,
    access_token: &str,
    room_id: &str,
    presence_key: &str,
) -> Result<(Channel, mpsc::UnboundedReceiver<RtEvent>)> {
    let (ws, _) = tokio_tungstenite::connect_async(cfg.realtime_url())
        .await
        .context("falha ao conectar no Realtime")?;
    let (mut sink, mut stream) = ws.split();

    let topic: Arc<str> = Arc::from(format!("realtime:room:{room_id}"));
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel::<RtEvent>();
    let next_ref = Arc::new(AtomicU64::new(2));

    // join
    let join_msg = json!({
        "topic": &*topic,
        "event": "phx_join",
        "payload": {
            "config": {
                "broadcast": { "ack": false, "self": false },
                "presence": { "key": presence_key, "enabled": true },
                "postgres_changes": [],
                "private": true
            },
            "access_token": access_token
        },
        "ref": JOIN_REF,
        "join_ref": JOIN_REF
    });
    sink.send(Message::Text(join_msg.to_string().into()))
        .await?;

    // escritor + heartbeat
    let hb_ref = next_ref.clone();
    let ev_tx_w = ev_tx.clone();
    tokio::spawn(async move {
        let mut hb = tokio::time::interval(Duration::from_secs(25));
        hb.tick().await;
        loop {
            tokio::select! {
                msg = out_rx.recv() => {
                    let Some(msg) = msg else { break };
                    if sink.send(Message::Text(msg.into())).await.is_err() {
                        let _ = ev_tx_w.send(RtEvent::Closed("conexão perdida".into()));
                        break;
                    }
                }
                _ = hb.tick() => {
                    let r = hb_ref.fetch_add(1, Ordering::Relaxed).to_string();
                    let msg = json!({"topic":"phoenix","event":"heartbeat","payload":{},"ref":r});
                    if sink.send(Message::Text(msg.to_string().into())).await.is_err() {
                        let _ = ev_tx_w.send(RtEvent::Closed("conexão perdida".into()));
                        break;
                    }
                }
            }
        }
        let _ = sink.close().await;
    });

    // leitor
    let topic_r = topic.clone();
    tokio::spawn(async move {
        while let Some(msg) = stream.next().await {
            let text = match msg {
                Ok(Message::Text(t)) => t,
                Ok(Message::Close(_)) => break,
                Ok(_) => continue,
                Err(e) => {
                    let _ = ev_tx.send(RtEvent::Closed(e.to_string()));
                    return;
                }
            };
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if v["topic"].as_str() != Some(&*topic_r) {
                continue;
            }
            let event = v["event"].as_str().unwrap_or_default();
            let payload = v["payload"].clone();
            let out = match event {
                "phx_reply" if v["ref"].as_str() == Some(JOIN_REF) => {
                    if payload["status"].as_str() == Some("ok") {
                        Some(RtEvent::Joined)
                    } else {
                        let reason = payload["response"]["reason"]
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| payload["response"].to_string());
                        Some(RtEvent::JoinError(reason))
                    }
                }
                "broadcast" => Some(RtEvent::Broadcast {
                    event: payload["event"].as_str().unwrap_or_default().to_string(),
                    payload: payload["payload"].clone(),
                }),
                "presence_state" => Some(RtEvent::PresenceState(payload)),
                "presence_diff" => Some(RtEvent::PresenceDiff(payload)),
                "phx_error" => Some(RtEvent::Closed("erro no canal".into())),
                "phx_close" => Some(RtEvent::Closed("canal fechado".into())),
                "system" if payload["status"].as_str() == Some("error") => Some(
                    RtEvent::JoinError(payload["message"].as_str().unwrap_or("erro").to_string()),
                ),
                _ => None,
            };
            if let Some(e) = out {
                if ev_tx.send(e).is_err() {
                    return;
                }
            }
        }
        let _ = ev_tx.send(RtEvent::Closed("conexão encerrada".into()));
    });

    Ok((
        Channel {
            out: out_tx,
            topic,
            next_ref,
        },
        ev_rx,
    ))
}
