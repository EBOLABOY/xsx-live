// src/rtc/protocol.rs — Xbox data-channel protocol messages + inbound parser
//
// Ported VERBATIM from the TypeScript authoritative sources:
//   ui/src/lib/connection/constants.ts     — load-bearing constants
//   ui/src/lib/connection/messages.ts      — message type shapes
//   ui/src/lib/connection/dataChannels.ts  — handshake sequence + routing
//
// Pure module: std + serde only.  No IO, no str0m/opus/ffmpeg/bytes.
// Compiles and tests under default `cargo test` (no feature flags).

use serde::{Deserialize, Serialize};

// ─────────────────────────────────────────────────────────────────────────────
// Load-bearing protocol constants
// (verbatim from constants.ts — do NOT change without re-verifying against
// the reference implementation and ui/public/app.js)
// ─────────────────────────────────────────────────────────────────────────────

/// Protocol version for the message-channel Handshake.
/// constants.ts: MESSAGE_HANDSHAKE_VERSION = "messageV1"
pub const MESSAGE_HANDSHAKE_VERSION: &str = "messageV1";

/// Correlation ID included in the message-channel Handshake.
/// constants.ts: MESSAGE_HANDSHAKE_ID = "be0bfc6d-1e83-4c8a-90ed-fa8601c5a179"
pub const MESSAGE_HANDSHAKE_ID: &str = "be0bfc6d-1e83-4c8a-90ed-fa8601c5a179";

/// Access key sent in the authorizationRequest on the control channel.
/// constants.ts: CONTROL_ACCESS_KEY = "4BDB3609-C1F1-4195-9B37-FEFF45DA8B8E"
pub const CONTROL_ACCESS_KEY: &str = "4BDB3609-C1F1-4195-9B37-FEFF45DA8B8E";

// ─────────────────────────────────────────────────────────────────────────────
// Outbound message types — message channel
// ─────────────────────────────────────────────────────────────────────────────

/// First message sent on the message channel after it opens.
/// Xbox responds with HandshakeAck.
///
/// messages.ts: HandshakeMessage
/// dataChannels.ts:138-143 (sendMessageHandshake)
/// app.js:457-464
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Handshake {
    /// Always "Handshake"
    #[serde(rename = "type")]
    pub msg_type: String,
    /// "messageV1"
    pub version: String,
    /// "be0bfc6d-1e83-4c8a-90ed-fa8601c5a179"
    pub id: String,
    /// "0"
    pub cv: String,
}

impl Handshake {
    /// Construct the wire-exact Handshake message.
    pub fn new() -> Self {
        Self {
            msg_type: "Handshake".to_owned(),
            version: MESSAGE_HANDSHAKE_VERSION.to_owned(),
            id: MESSAGE_HANDSHAKE_ID.to_owned(),
            cv: "0".to_owned(),
        }
    }
}

impl Default for Handshake {
    fn default() -> Self {
        Self::new()
    }
}

/// Config / property message sent on the message channel after HandshakeAck.
/// Wraps a JSON-stringified content payload with a target path.
///
/// messages.ts: MessageChannelMessage
/// dataChannels.ts:258-268 (sendConfigMessages)
/// app.js:540-548
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DcMessage {
    /// Always "Message"
    #[serde(rename = "type")]
    pub msg_type: String,
    /// JSON.stringify(payload) — the content is already a JSON string
    pub content: String,
    /// UUID v4 (generated per message)
    pub id: String,
    /// e.g. "/streaming/systemUi/configuration"
    pub target: String,
    /// Always ""
    pub cv: String,
}

impl DcMessage {
    /// Construct a DcMessage with a pre-generated id.
    pub fn new(target: impl Into<String>, content: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            msg_type: "Message".to_owned(),
            content: content.into(),
            id: id.into(),
            target: target.into(),
            cv: String::new(),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Outbound message types — control channel
// ─────────────────────────────────────────────────────────────────────────────

/// Authorization request sent on the control channel immediately after HandshakeAck.
///
/// messages.ts: AuthorizationRequest
/// dataChannels.ts:164-168 (sendControlAuth)
/// app.js:483-487
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ControlAuthorization {
    pub message: String,
    #[serde(rename = "accessKey")]
    pub access_key: String,
}

/// Build the wire-exact authorizationRequest message.
pub fn control_authorization() -> ControlAuthorization {
    ControlAuthorization {
        message: "authorizationRequest".to_owned(),
        access_key: CONTROL_ACCESS_KEY.to_owned(),
    }
}

/// Keyframe (I-frame) request sent on the control channel.
///
/// messages.ts: KeyframeRequest
/// constants.ts: KEYFRAME_REQUEST = { message: "videoKeyframeRequested", ifrRequested: true }
/// dataChannels.ts:175-176 (sendControlAuth → setTimeout)
/// app.js:493-497
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KeyframeRequest {
    pub message: String,
    #[serde(rename = "ifrRequested")]
    pub ifr_requested: bool,
}

/// Build the wire-exact videoKeyframeRequested message.
pub fn keyframe_request() -> KeyframeRequest {
    KeyframeRequest {
        message: "videoKeyframeRequested".to_owned(),
        ifr_requested: true,
    }
}

/// Gamepad connect/disconnect notification on the control channel.
///
/// messages.ts: GamepadChangedMessage
/// dataChannels.ts:197-202 (sendInputStart)
/// app.js:509-514
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GamepadChanged {
    pub message: String,
    #[serde(rename = "gamepadIndex")]
    pub gamepad_index: u32,
    #[serde(rename = "wasAdded")]
    pub was_added: bool,
}

/// Build the wire-exact gamepadChanged message (index 0, wasAdded=true).
pub fn gamepad_changed() -> GamepadChanged {
    GamepadChanged {
        message: "gamepadChanged".to_owned(),
        gamepad_index: 0,
        was_added: true,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Stream quality — what we ask the console's encoder for
// ─────────────────────────────────────────────────────────────────────────────

/// Requested stream quality.  `Auto` resolves from the client device
/// (phones/tablets → 720p, desktops → 1080p).
///
/// The console honours two levers (see kite's `rtc/options.rs`):
///   - frame size: the `/streaming/characteristics/dimensionschanged` config
///     message (`preferredWidth/Height` + `supportsCustomResolution:true`),
///   - bitrate cap: `b=AS` / `b=TIAS` in the SDP offer's video section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    #[default]
    Auto,
    High,
    Medium,
    Low,
}

impl Quality {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "high" | "hd" | "1080" => Some(Self::High),
            "medium" | "mid" | "720" => Some(Self::Medium),
            "low" | "smooth" => Some(Self::Low),
            _ => None,
        }
    }

    /// Resolve `Auto` for a device class.
    pub fn resolve(self, mobile: bool) -> Self {
        match self {
            Self::Auto => {
                if mobile {
                    Self::Medium
                } else {
                    Self::High
                }
            }
            other => other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    /// Frame size asked of the console, as (width, height).
    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Low | Self::Medium => (1280, 720),
            Self::Auto | Self::High => (1920, 1080),
        }
    }

    /// Video bitrate cap in kbps (SDP `b=AS` / `b=TIAS`).
    pub fn max_bitrate_kbps(self) -> u32 {
        match self {
            Self::Low => 4_000,
            Self::Medium => 8_000,
            Self::Auto | Self::High => 15_000,
        }
    }
}

/// Content of the `/streaming/characteristics/dimensionschanged` config message.
/// `supportsCustomResolution:true` is what lets the console encode below its
/// native output resolution (the reference web client sends it too).
pub fn dimensions_content(width: u32, height: u32) -> String {
    format!(
        r#"{{"horizontal":{width},"vertical":{height},"preferredWidth":{width},"preferredHeight":{height},"safeAreaLeft":0,"safeAreaTop":0,"safeAreaRight":{width},"safeAreaBottom":{height},"supportsCustomResolution":true}}"#
    )
}

/// Cap the video bitrate in an SDP offer: `b=AS` and `b=TIAS` lines right after
/// the video section's `c=` line (RFC 4566). Any cap already there is replaced.
/// A video section without a `c=` line is left uncapped.
pub fn cap_video_bitrate(sdp: &str, max_kbps: Option<u32>) -> String {
    let eol = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: Vec<String> = Vec::new();
    let mut in_video = false;
    for line in sdp.split('\n').map(|l| l.trim_end_matches('\r')) {
        if line.starts_with("m=") {
            in_video = line.starts_with("m=video");
        } else if in_video && (line.starts_with("b=AS:") || line.starts_with("b=TIAS:")) {
            continue;
        }
        out.push(line.to_owned());
        if in_video && line.starts_with("c=") {
            if let Some(kbps) = max_kbps {
                out.push(format!("b=AS:{kbps}"));
                out.push(format!("b=TIAS:{}", u64::from(kbps) * 1000));
            }
        }
    }
    out.join(eol)
}

// ─────────────────────────────────────────────────────────────────────────────
// Config messages — the 6 /streaming/* messages sent after HandshakeAck
// ─────────────────────────────────────────────────────────────────────────────

/// A config target+content pair (before wrapping in a DcMessage).
#[derive(Debug, Clone)]
pub struct ConfigEntry {
    pub target: &'static str,
    pub content: &'static str,
}

/// The 6 /streaming/* config entries, verbatim from dataChannels.ts:219-252.
/// Callers wrap each in a DcMessage with a generated UUID id.
///
/// dataChannels.ts:219-252 (sendConfigMessages → configs array)
/// app.js:528-535
pub const CONFIG_ENTRIES: [ConfigEntry; 6] = [
    ConfigEntry {
        target: "/streaming/systemUi/configuration",
        content: r#"{"systemUis":[],"version":[0,2,0]}"#,
    },
    ConfigEntry {
        target: "/streaming/properties/clientappinstallidchanged",
        content: r#"{"clientAppInstallId":"c97d7ee0-73b2-4239-bf1d-9d805a338429"}"#,
    },
    ConfigEntry {
        target: "/streaming/characteristics/orientationchanged",
        content: r#"{"orientation":0}"#,
    },
    ConfigEntry {
        target: "/streaming/characteristics/touchinputenabledchanged",
        content: r#"{"touchInputEnabled":false}"#,
    },
    ConfigEntry {
        target: "/streaming/characteristics/clientdevicecapabilities",
        content: "{}",
    },
    ConfigEntry {
        target: "/streaming/characteristics/dimensionschanged",
        content: r#"{"horizontal":1920,"vertical":1080,"preferredWidth":1920,"preferredHeight":1080,"safeAreaLeft":0,"safeAreaTop":0,"safeAreaRight":1920,"safeAreaBottom":1080,"supportsCustomResolution":true}"#,
    },
];

/// Build the 6 /streaming/* config DcMessages with the given id generator,
/// asking the console for a `width` × `height` stream.
///
/// The `make_id` closure is called once per message to produce a UUID v4.
/// In production, pass `|| uuid_v4()`.  In tests, pass a deterministic string.
///
/// dataChannels.ts:255-269 (sendConfigMessages)
pub fn config_messages_for(
    mut make_id: impl FnMut() -> String,
    width: u32,
    height: u32,
) -> Vec<DcMessage> {
    CONFIG_ENTRIES
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let content = if i == CONFIG_ENTRIES.len() - 1 {
                dimensions_content(width, height)
            } else {
                e.content.to_owned()
            };
            DcMessage::new(e.target, content, make_id())
        })
        .collect()
}

/// Build the 6 /streaming/* config DcMessages for the default 1920×1080 stream.
pub fn config_messages(make_id: impl FnMut() -> String) -> Vec<DcMessage> {
    config_messages_for(make_id, 1920, 1080)
}

// ─────────────────────────────────────────────────────────────────────────────
// Inbound message parser
// ─────────────────────────────────────────────────────────────────────────────

/// Disconnect reason from a serverInitiatedDisconnect message.
///
/// messages.ts: ServerDisconnectContent.reason
/// dataChannels.ts:317-327 (handleJsonMessage → WarningForBeingIdle / else branch)
#[derive(Debug, Clone, PartialEq)]
pub enum DisconnectReason {
    /// Xbox is about to kick for idle; `seconds_until_kick` is the countdown.
    /// dataChannels.ts:317-321
    WarningForBeingIdle { seconds_until_kick: u32 },
    /// Session terminated because the user was idle too long.
    /// dataChannels.ts:322-327
    KickForBeingIdle,
    /// Any other disconnect reason string.
    Other(String),
}

/// Typed variants of inbound data-channel messages.
///
/// Covers the cases the TS routes explicitly; all others → Unknown.
/// parse_message never panics — unknown/malformed input yields Unknown.
#[derive(Debug, Clone, PartialEq)]
pub enum InboundMsg {
    /// Xbox acknowledged our Handshake.
    /// messages.ts: HandshakeAckMessage
    /// dataChannels.ts:297-300
    HandshakeAck,
    /// Xbox sent a serverInitiatedDisconnect.
    /// messages.ts: ServerDisconnectMessage / ServerDisconnectContent
    /// dataChannels.ts:305-328
    ServerDisconnect(DisconnectReason),
    /// Any other message — do NOT panic on unrecognized input.
    Unknown,
}

/// Parse a raw UTF-8 byte slice from a data channel into an InboundMsg.
///
/// Mirrors the JS handleJsonMessage logic:
///   - type == "HandshakeAck"                       → HandshakeAck
///   - type == "TransactionStart"|"Message"
///     AND target includes "serverInitiatedDisconnect"
///     → ServerDisconnect(reason)
///   - anything else (or parse failure)              → Unknown
///
/// dataChannels.ts:283-329 (handleJsonMessage)
/// app.js:396-440
pub fn parse_message(bytes: &[u8]) -> InboundMsg {
    // Decode UTF-8; non-UTF-8 input → Unknown
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => return InboundMsg::Unknown,
    };

    // Parse as a generic JSON object; non-JSON → Unknown
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return InboundMsg::Unknown,
    };

    // Extract the type field (TS checks both "type" and "Type")
    let msg_type = value
        .get("type")
        .or_else(|| value.get("Type"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    // ── HandshakeAck ─────────────────────────────────────────────────────────
    // dataChannels.ts:297-300 / app.js:401-404
    if msg_type == "HandshakeAck" {
        return InboundMsg::HandshakeAck;
    }

    // ── Server-initiated disconnect ────────────────────────────────────────────
    // dataChannels.ts:305-328 / app.js:407-438
    if msg_type == "TransactionStart" || msg_type == "Message" {
        let target = value
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if target.contains("serverInitiatedDisconnect") {
            let raw_content = value
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("{}");

            // Parse inner content JSON
            let content: serde_json::Value =
                serde_json::from_str(raw_content).unwrap_or(serde_json::Value::Null);

            let reason = content
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown reason");

            let disconnect_reason = if reason == "WarningForBeingIdle" {
                // dataChannels.ts:318-321
                let secs = content
                    .get("secondsUntilKick")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(120) as u32;
                DisconnectReason::WarningForBeingIdle {
                    seconds_until_kick: secs,
                }
            } else if reason == "KickForBeingIdle" {
                DisconnectReason::KickForBeingIdle
            } else {
                DisconnectReason::Other(reason.to_owned())
            };

            return InboundMsg::ServerDisconnect(disconnect_reason);
        }
    }

    InboundMsg::Unknown
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Outbound: Handshake ──────────────────────────────────────────────────

    #[test]
    fn handshake_serializes_exact_json() {
        let h = Handshake::new();
        assert_eq!(serde_json::to_value(&h).unwrap(), serde_json::from_str::<serde_json::Value>(r#"
        {
          "type": "Handshake",
          "version": "messageV1",
          "id": "be0bfc6d-1e83-4c8a-90ed-fa8601c5a179",
          "cv": "0"
        }
        "#).unwrap());
    }

    #[test]
    fn handshake_field_values() {
        let h = Handshake::new();
        assert_eq!(h.msg_type, "Handshake");
        assert_eq!(h.version, MESSAGE_HANDSHAKE_VERSION);
        assert_eq!(h.id, MESSAGE_HANDSHAKE_ID);
        assert_eq!(h.cv, "0");
    }

    // ── Outbound: Control authorization ──────────────────────────────────────

    #[test]
    fn control_authorization_serializes_exact_json() {
        let auth = control_authorization();
        assert_eq!(serde_json::to_value(&auth).unwrap(), serde_json::from_str::<serde_json::Value>(r#"
        {
          "message": "authorizationRequest",
          "accessKey": "4BDB3609-C1F1-4195-9B37-FEFF45DA8B8E"
        }
        "#).unwrap());
    }

    // ── Outbound: Keyframe request ────────────────────────────────────────────

    #[test]
    fn keyframe_request_serializes_exact_json() {
        let kf = keyframe_request();
        assert_eq!(serde_json::to_value(&kf).unwrap(), serde_json::from_str::<serde_json::Value>(r#"
        {
          "message": "videoKeyframeRequested",
          "ifrRequested": true
        }
        "#).unwrap());
    }

    // ── Outbound: GamepadChanged ──────────────────────────────────────────────

    #[test]
    fn gamepad_changed_serializes_exact_json() {
        let gc = gamepad_changed();
        assert_eq!(serde_json::to_value(&gc).unwrap(), serde_json::from_str::<serde_json::Value>(r#"
        {
          "message": "gamepadChanged",
          "gamepadIndex": 0,
          "wasAdded": true
        }
        "#).unwrap());
    }

    // ── Outbound: Config messages ─────────────────────────────────────────────

    #[test]
    fn config_messages_count_is_6() {
        let msgs = config_messages(|| "test-id".to_owned());
        assert_eq!(msgs.len(), 6);
    }

    #[test]
    fn config_messages_targets_in_order() {
        let msgs = config_messages(|| "test-id".to_owned());
        let targets: Vec<&str> = msgs.iter().map(|m| m.target.as_str()).collect();
        assert_eq!(
            targets,
            &[
                "/streaming/systemUi/configuration",
                "/streaming/properties/clientappinstallidchanged",
                "/streaming/characteristics/orientationchanged",
                "/streaming/characteristics/touchinputenabledchanged",
                "/streaming/characteristics/clientdevicecapabilities",
                "/streaming/characteristics/dimensionschanged",
            ]
        );
    }

    #[test]
    fn config_messages_type_and_cv() {
        let msgs = config_messages(|| "test-id".to_owned());
        for msg in &msgs {
            assert_eq!(msg.msg_type, "Message");
            assert_eq!(msg.cv, "");
        }
    }

    /// Snapshot the full 6 config messages with deterministic IDs.
    #[test]
    fn config_messages_snapshot() {
        // Use deterministic IDs for snapshot stability.
        let mut counter = 0u32;
        let msgs = config_messages(|| {
            counter += 1;
            format!("00000000-0000-4000-8000-{:012}", counter)
        });
        for (index,msg) in msgs.iter().enumerate() {
            let content:serde_json::Value=serde_json::from_str(&msg.content).unwrap();
            assert!(content.is_object());
            assert_eq!(msg.id,format!("00000000-0000-4000-8000-{:012}",index+1));
        }
        assert_eq!(serde_json::from_str::<serde_json::Value>(&msgs[1].content).unwrap()["clientAppInstallId"],"c97d7ee0-73b2-4239-bf1d-9d805a338429");
    }

    /// Snapshot the systemUi config content (most complex payload).
    #[test]
    fn config_system_ui_content() {
        let entry = &CONFIG_ENTRIES[0];
        assert_eq!(entry.target, "/streaming/systemUi/configuration");
        // Verify the content parses as valid JSON with the right shape.
        let parsed: serde_json::Value = serde_json::from_str(entry.content).unwrap();
        assert_eq!(parsed["systemUis"], serde_json::json!([]));
        assert_eq!(parsed["version"], serde_json::json!([0, 2, 0]));
    }

    /// Snapshot the dimensionschanged config content.
    #[test]
    fn config_dimensions_content() {
        let entry = &CONFIG_ENTRIES[5];
        assert_eq!(entry.target, "/streaming/characteristics/dimensionschanged");
        let parsed: serde_json::Value = serde_json::from_str(entry.content).unwrap();
        assert_eq!(parsed["horizontal"], 1920);
        assert_eq!(parsed["vertical"], 1080);
        assert_eq!(parsed["preferredWidth"], 1920);
        assert_eq!(parsed["preferredHeight"], 1080);
        assert_eq!(parsed["safeAreaLeft"], 0);
        assert_eq!(parsed["safeAreaTop"], 0);
        assert_eq!(parsed["safeAreaRight"], 1920);
        assert_eq!(parsed["safeAreaBottom"], 1080);
        assert_eq!(parsed["supportsCustomResolution"], true);
    }

    #[test]
    fn config_messages_for_720p_sets_dimensions_and_flag() {
        let msgs = config_messages_for(|| "id".to_owned(), 1280, 720);
        let parsed: serde_json::Value = serde_json::from_str(&msgs[5].content).unwrap();
        assert_eq!(parsed["horizontal"], 1280);
        assert_eq!(parsed["vertical"], 720);
        assert_eq!(parsed["preferredWidth"], 1280);
        assert_eq!(parsed["preferredHeight"], 720);
        assert_eq!(parsed["safeAreaRight"], 1280);
        assert_eq!(parsed["safeAreaBottom"], 720);
        assert_eq!(parsed["supportsCustomResolution"], true);
        assert_eq!(msgs[0].content, CONFIG_ENTRIES[0].content);
    }

    #[test]
    fn quality_resolution_and_caps() {
        assert_eq!(Quality::Auto.resolve(false), Quality::High);
        assert_eq!(Quality::Auto.resolve(true), Quality::Medium);
        assert_eq!(Quality::High.dimensions(), (1920, 1080));
        assert_eq!(Quality::Medium.dimensions(), (1280, 720));
        assert_eq!(Quality::Low.dimensions(), (1280, 720));
        assert_eq!(Quality::High.max_bitrate_kbps(), 15_000);
        assert_eq!(Quality::Medium.max_bitrate_kbps(), 8_000);
        assert_eq!(Quality::Low.max_bitrate_kbps(), 4_000);
        assert_eq!(Quality::parse("720"), Some(Quality::Medium));
        assert_eq!(Quality::parse("nope"), None);
    }

    #[test]
    fn bitrate_cap_goes_after_video_c_line() {
        let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:111 opus/48000/2\r\n\
                   m=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:96 H264/90000\r\n";
        let out = cap_video_bitrate(sdp, Some(8000));
        assert!(out.contains("m=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\nb=AS:8000\r\nb=TIAS:8000000\r\na=rtpmap:96"));
        let audio = &out[out.find("m=audio").unwrap()..out.find("m=video").unwrap()];
        assert!(!audio.contains("b="));
        let twice = cap_video_bitrate(&cap_video_bitrate(sdp, Some(8000)), Some(4000));
        assert!(twice.contains("b=AS:4000"));
        assert!(!twice.contains("b=AS:8000"));
        assert_eq!(twice.matches("b=AS:").count(), 1);
    }

    // ── Inbound: parse_message ────────────────────────────────────────────────

    #[test]
    fn parse_handshake_ack() {
        let json = br#"{"type":"HandshakeAck"}"#;
        assert_eq!(parse_message(json), InboundMsg::HandshakeAck);
    }

    #[test]
    fn parse_handshake_ack_with_extra_fields() {
        let json = br#"{"type":"HandshakeAck","extraField":"ignored","version":"1.0"}"#;
        assert_eq!(parse_message(json), InboundMsg::HandshakeAck);
    }

    #[test]
    fn parse_server_disconnect_warning_for_idle() {
        let content = r#"{"reason":"WarningForBeingIdle","secondsUntilKick":60}"#;
        let msg = serde_json::json!({
            "type": "TransactionStart",
            "target": "serverInitiatedDisconnect",
            "content": content
        });
        let bytes = serde_json::to_vec(&msg).unwrap();
        assert_eq!(
            parse_message(&bytes),
            InboundMsg::ServerDisconnect(DisconnectReason::WarningForBeingIdle {
                seconds_until_kick: 60
            })
        );
    }

    #[test]
    fn parse_server_disconnect_kick_for_idle() {
        let content = r#"{"reason":"KickForBeingIdle"}"#;
        let msg = serde_json::json!({
            "type": "Message",
            "target": "path/serverInitiatedDisconnect/extra",
            "content": content
        });
        let bytes = serde_json::to_vec(&msg).unwrap();
        assert_eq!(
            parse_message(&bytes),
            InboundMsg::ServerDisconnect(DisconnectReason::KickForBeingIdle)
        );
    }

    #[test]
    fn parse_server_disconnect_other_reason() {
        let content = r#"{"reason":"SomeOtherReason"}"#;
        let msg = serde_json::json!({
            "type": "TransactionStart",
            "target": "serverInitiatedDisconnect",
            "content": content
        });
        let bytes = serde_json::to_vec(&msg).unwrap();
        assert_eq!(
            parse_message(&bytes),
            InboundMsg::ServerDisconnect(DisconnectReason::Other("SomeOtherReason".to_owned()))
        );
    }

    #[test]
    fn parse_idle_warning_default_seconds_when_missing() {
        // secondsUntilKick absent → defaults to 120 (matches TS: ?? 120)
        let content = r#"{"reason":"WarningForBeingIdle"}"#;
        let msg = serde_json::json!({
            "type": "TransactionStart",
            "target": "serverInitiatedDisconnect",
            "content": content
        });
        let bytes = serde_json::to_vec(&msg).unwrap();
        assert_eq!(
            parse_message(&bytes),
            InboundMsg::ServerDisconnect(DisconnectReason::WarningForBeingIdle {
                seconds_until_kick: 120
            })
        );
    }

    #[test]
    fn parse_unknown_message_type() {
        let json = br#"{"type":"SomethingElse","data":"value"}"#;
        assert_eq!(parse_message(json), InboundMsg::Unknown);
    }

    #[test]
    fn parse_non_disconnect_message_type() {
        // "Message" type but target does NOT include serverInitiatedDisconnect → Unknown
        let msg = serde_json::json!({
            "type": "Message",
            "target": "/streaming/systemUi/configuration",
            "content": "{}"
        });
        let bytes = serde_json::to_vec(&msg).unwrap();
        assert_eq!(parse_message(&bytes), InboundMsg::Unknown);
    }

    #[test]
    fn parse_non_utf8_input() {
        let bytes = &[0xFF, 0xFE, 0x00, 0x01];
        assert_eq!(parse_message(bytes), InboundMsg::Unknown);
    }

    #[test]
    fn parse_invalid_json() {
        let bytes = b"not json at all";
        assert_eq!(parse_message(bytes), InboundMsg::Unknown);
    }

    #[test]
    fn parse_empty_bytes() {
        assert_eq!(parse_message(&[]), InboundMsg::Unknown);
    }
}
