//! Fábrica de PeerConnections / trilhas WebRTC.

use anyhow::Result;
use std::sync::Arc;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS};
use webrtc::api::{APIBuilder, API};
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

use crate::config::{Config, STUN_SERVERS};

pub fn build_api() -> Result<Arc<API>> {
    let mut m = MediaEngine::default();
    m.register_default_codecs()?;
    let mut registry = Registry::new();
    registry = register_default_interceptors(registry, &mut m)?;
    Ok(Arc::new(
        APIBuilder::new()
            .with_media_engine(m)
            .with_interceptor_registry(registry)
            .build(),
    ))
}

fn rtc_config(cfg: &Config) -> RTCConfiguration {
    let mut ice_servers = vec![RTCIceServer {
        urls: STUN_SERVERS.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }];
    if let Some(t) = &cfg.turn {
        ice_servers.push(RTCIceServer {
            urls: vec![t.url.clone()],
            username: t.username.clone(),
            credential: t.credential.clone(),
            ..Default::default()
        });
    }
    RTCConfiguration {
        ice_servers,
        ..Default::default()
    }
}

pub async fn new_peer(api: &API, cfg: &Config) -> Result<Arc<RTCPeerConnection>> {
    Ok(Arc::new(api.new_peer_connection(rtc_config(cfg)).await?))
}

/// Uma única trilha é compartilhada por todos os espectadores (o encoder roda uma vez só).
pub fn video_track() -> Arc<TrackLocalStaticSample> {
    Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_H264.to_owned(),
            clock_rate: 90000,
            channels: 0,
            sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                .to_owned(),
            rtcp_feedback: vec![],
        },
        "video".to_owned(),
        "tsuushare".to_owned(),
    ))
}

pub fn audio_track() -> Arc<TrackLocalStaticSample> {
    Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_OPUS.to_owned(),
            clock_rate: 48000,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1;stereo=1".to_owned(),
            rtcp_feedback: vec![],
        },
        "audio".to_owned(),
        "tsuushare".to_owned(),
    ))
}
