// Headless LAN-only encoded-media receiver. Upstream references are pinned in UPSTREAM_COMMIT.
use anyhow::{anyhow, bail, Context, Result};
use std::{
    net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket},
    sync::Arc,
    time::{Duration, Instant},
};
use str0m::channel::{ChannelConfig, ChannelId};
use str0m::change::SdpAnswer;
use str0m::media::{Direction, MediaKind};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, mpsc};
use xsx_native::play::{self, Media, PlayHub, Signal};
use xsx_native::relay::MediaRelay;
use xsx_native::rtc::input::{encode_gamepad, GamepadFrame};
use xsx_native::rtc::protocol::{self, InboundMsg, Quality};
use xsx_native::{auth::XboxAuth, xhome::XHomeClient};

const CHANNELS: [(&str, &str); 4] = [
    ("chat", "chatV1"),
    ("control", "controlV1"),
    ("message", "messageV1"),
    ("input", "1.0"),
];

/// Idle gamepad cadence: one neutral report every 62 ticks (~1 s at 16 ms).
const IDLE_FRAME_EVERY: u32 = 62;

fn uuid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS randomness");
    b[6] = (b[6] & 15) | 64;
    b[8] = (b[8] & 63) | 128;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn write_dc(rtc: &mut Rtc, id: Option<ChannelId>, v: &impl serde::Serialize) {
    if let Some(id) = id {
        if let Some(mut ch) = rtc.channel(id) {
            let _ = ch.write(true, &serde_json::to_vec(v).expect("protocol serialization"));
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_ansi(false).with_env_filter("warn").init();
    match std::env::args().nth(1).as_deref() {
        Some("--healthcheck") => return xsx_native::health::check(),
        Some("--auth-check") => {
            let _ = XboxAuth::new().get_auth_header().await.context("Authorization check failed")?;
            println!("AUTH_CHECK valid=true");
            return Ok(());
        }
        Some(_) => bail!("Unknown option"),
        None => {}
    }
    let (shutdown_tx, mut shutdown) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = term.recv() => {},
            _ = tokio::signal::ctrl_c() => {}
        }
        let _ = shutdown_tx.send(true);
    });
    let initial = xsx_native::control::ControlState::load().context("Control state")?;
    let (control_tx, mut control) = tokio::sync::watch::channel(initial);
    // Opening the play page turns streaming on automatically when paused.
    let auto_tx = control_tx.clone();
    let auto_enable: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let cur = auto_tx.borrow().clone();
        if cur.enabled { return; }
        let next = cur.apply(xsx_native::control::Action::Start);
        if next.save().is_ok() {
            auto_tx.send_replace(next.clone());
            println!("AUTO_ENABLE enabled=true revision={}", next.revision);
        }
    });
    let control_for_play = control_tx.subscribe();
    xsx_native::dashboard::start(control_tx).await?;

    // Fan-out of received media to direct WebRTC play sessions, plus the
    // signal path (browser input / keyframe requests) back into this loop.
    let (media_tx, _) = broadcast::channel::<Media>(128);
    let (signal_tx, mut signal_rx) = mpsc::channel::<Signal>(256);
    // Stream quality asked by the active browser (resolved: Auto never lands
    // here).  A change restarts the Xbox leg so the new SDP bitrate cap and
    // dimensionschanged take effect.
    let (quality_tx, mut quality_rx) = tokio::sync::watch::channel(Quality::Auto);
    let hub = PlayHub::new(media_tx.clone(), signal_tx, auto_enable, control_for_play, quality_tx);
    play::start(hub.clone()).await?;

    loop {
        if *shutdown.borrow() {
            break;
        }
        let desired = control.borrow_and_update().clone();
        if !desired.enabled {
            xsx_native::health::update("paused", serde_json::json!({"control_revision": desired.revision}))?;
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(20)) => {},
                _ = shutdown.changed() => {},
                _ = control.changed() => {},
                _ = signal_rx.recv() => {}
            }
            continue;
        }
        xsx_native::health::update("connecting", serde_json::json!({"control_revision": desired.revision}))?;
        let outcome = run_session(shutdown.clone(), control.clone(), desired.revision, &media_tx, &hub, &mut signal_rx, &quality_rx).await;
        if *shutdown.borrow() {
            break;
        }
        if control.borrow().revision != desired.revision {
            continue;
        }
        if let Err(e) = &outcome {
            if e.to_string() == "QUALITY_CHANGED" {
                println!("STREAM_QUALITY_RESTART");
                let _ = quality_rx.borrow_and_update();
                continue;
            }
        }
        let offline = outcome.as_ref().err().is_some_and(|e| e.to_string() == "CONSOLE_OFFLINE");
        let delay = if offline { 60 } else { 10 };
        if let Err(e) = outcome {
            println!("SESSION_RETRY delay_seconds={delay} reason={e}");
        }
        xsx_native::health::update(if offline { "waiting_console" } else { "retrying" }, serde_json::json!({"retry_seconds": delay, "control_revision": desired.revision}))?;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {},
            _ = shutdown.changed() => {},
            _ = control.changed() => {},
            _ = quality_rx.changed() => { let _ = quality_rx.borrow_and_update(); }
        }
    }
    xsx_native::health::update("stopped", serde_json::json!({}))?;
    println!("STOPPED");
    Ok(())
}

/// Resolve when the control state changes in a way that must end the current
/// Xbox session (paused, revision bumped by start/stop/restart). Pure
/// busy_guard toggles are ignored so they never interrupt an active stream.
async fn session_control_changed(
    control: &mut tokio::sync::watch::Receiver<xsx_native::control::ControlState>,
    revision: u64,
) -> bool {
    loop {
        if control.changed().await.is_err() { return true; }
        let relevant = {
            let c = control.borrow();
            !c.enabled || c.revision != revision
        };
        if relevant { return true; }
    }
}

async fn run_session(
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    mut control: tokio::sync::watch::Receiver<xsx_native::control::ControlState>,
    revision: u64,
    media_tx: &broadcast::Sender<Media>,
    _hub: &PlayHub,
    signal_rx: &mut mpsc::Receiver<Signal>,
    quality_rx: &tokio::sync::watch::Receiver<Quality>,
) -> Result<()> {
    // Auto (nobody has picked a quality yet) → desktop default: 1080p / 15 Mbps.
    // Mark the current value as seen so `changed()` below only fires on a
    // later switch.
    let mut q_rx = quality_rx.clone();
    let quality = q_rx.borrow_and_update().resolve(false);
    let setup = async {
        let auth = XboxAuth::new();
        if !auth.load_cached_tokens().await.context("Authorization unavailable")? {
            bail!("AUTH_REQUIRED");
        }
        let mut client = XHomeClient::new(auth);
        client.login().await.context("xHome login")?;
        let consoles = client.get_consoles().await.context("console discovery")?;
        let configured = std::env::var("XBOX_SERVER_ID").ok();
        let console = consoles
            .iter()
            .find(|c| c.power_state.eq_ignore_ascii_case("On") && configured.as_ref().is_none_or(|id| id == &c.server_id))
            .ok_or_else(|| anyhow!("CONSOLE_OFFLINE"))?;
        println!("CONSOLE selected=true power_state={}", console.power_state);
        let cfg = client.create_session(&console.server_id, Some(&console.play_path)).await.context("session setup")?;
        Ok::<_, anyhow::Error>((client, cfg))
    };
    let (client, cfg) = tokio::select! {
        value = tokio::time::timeout(Duration::from_secs(170), setup) => value.context("Session setup timed out")??,
        _ = shutdown.changed() => return Ok(()),
        _ = session_control_changed(&mut control, revision) => return Ok(())
    };
    let pulse_client = client.clone();
    let pulse_path = cfg.session_path.clone();
    let pulse_seconds = (cfg.keep_alive_pulse_seconds.unwrap_or(30) as u64 / 2).clamp(10, 20);
    let keep_task = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(pulse_seconds)).await;
            match pulse_client.send_keepalive(&pulse_path).await {
                Ok(_) => {}
                Err(e) => {
                    if e.to_string().contains("400") {
                        println!("API_KEEPALIVE state=not_needed");
                        break;
                    }
                    println!("API_KEEPALIVE state=retry");
                }
            }
        }
    });
    let result = tokio::select! {
        value = receive(&client, &cfg.session_path, revision, media_tx, signal_rx, quality) => value,
        _ = shutdown.changed() => { println!("STOP_REQUESTED"); Ok(()) },
        _ = session_control_changed(&mut control, revision) => { println!("CONTROL_SESSION_END"); Ok(()) },
        _ = q_rx.changed() => { println!("QUALITY_CHANGED"); bail!("QUALITY_CHANGED") }
    };
    keep_task.abort();
    let _ = keep_task.await;
    match tokio::time::timeout(Duration::from_secs(8), client.delete_session(&cfg.session_path)).await {
        Ok(Ok(_)) => println!("SESSION_CLOSED"),
        _ => println!("SESSION_CLOSE pending_expiry=true"),
    }
    result
}

async fn receive(
    client: &XHomeClient,
    path: &str,
    revision: u64,
    media_tx: &broadcast::Sender<Media>,
    signal_rx: &mut mpsc::Receiver<Signal>,
    quality: Quality,
) -> Result<()> {
    let xbox_ip: IpAddr = std::env::var("XBOX_IP").unwrap_or_else(|_| "192.168.1.180".into()).parse()?;
    let probe = StdUdpSocket::bind("0.0.0.0:0")?;
    probe.connect(SocketAddr::new(xbox_ip, 9002))?;
    let local_ip = probe.local_addr()?.ip();
    drop(probe);
    let udp = UdpSocket::bind(SocketAddr::new(local_ip, 0)).await?;
    let local = udp.local_addr()?;
    let mut rtc = Rtc::new(Instant::now());
    rtc.add_local_candidate(Candidate::host(local, "udp").map_err(|e| anyhow!("{e}"))?);
    let mut control = None;
    let mut message = None;
    let mut input = None;
    let (video_mid, offer, pending) = {
        let mut change = rtc.sdp_api();
        for (label, proto) in CHANNELS {
            let id = change.add_channel_with_config(ChannelConfig { label: label.into(), ordered: true, protocol: proto.into(), negotiated: None, ..Default::default() });
            if label == "control" { control = Some(id); }
            if label == "message" { message = Some(id); }
            if label == "input" { input = Some(id); }
        }
        let mid = change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let (offer, p) = change.apply().ok_or_else(|| anyhow!("No SDP offer"))?;
        (mid, offer.to_sdp_string(), p)
    };
    // Ask the console's encoder for the requested size / bitrate cap.  The
    // cap is carried in the SDP offer (b=AS / b=TIAS in the video section);
    // the frame size travels in the dimensionschanged config message below.
    let offer = protocol::cap_video_bitrate(&offer, Some(quality.max_bitrate_kbps()));
    let (stream_w, stream_h) = quality.dimensions();
    println!("STREAM_QUALITY quality={} dims={}x{} cap_kbps={}", quality.label(), stream_w, stream_h, quality.max_bitrate_kbps());
    let answer = client.exchange_sdp_offer(path, &offer).await.context("SDP exchange")?;
    println!("SDP dtls={} sdes={}", answer.contains("a=fingerprint:"), answer.contains("a=crypto:"));
    let filtered = answer.lines().filter(|l| !l.starts_with("a=candidate:")).collect::<Vec<_>>().join("\r\n") + "\r\n";
    rtc.sdp_api().accept_answer(pending, SdpAnswer::from_sdp_string(&filtered).map_err(|e| anyhow!("{e}"))?).map_err(|e| anyhow!("{e}"))?;
    let direct = format!("candidate:1 1 UDP 2130706431 {} 9002 typ host", xbox_ip);
    rtc.add_remote_candidate(Candidate::from_sdp_string(&direct).map_err(|e| anyhow!("{e}"))?);
    for c in offer.lines().filter_map(|l| l.strip_prefix("a=")).filter(|l| l.starts_with("candidate:")) {
        let _ = client.send_ice_candidate(path, c).await;
    }
    println!("LAN_ONLY peer={} local={}", xbox_ip, local.ip());
    let mut relay = match std::env::var("OUTPUT_RTMP") {
        Ok(url) => Some(MediaRelay::new(&url)?),
        Err(_) => None,
    };
    let mut last_video = Instant::now();
    let mut input_seq = 0u32;
    // Shared cooldown for every keyframe request (periodic 2 s refresh, browser
    // PLI/KeyframeRequest, broadcast lag).  A decoder in trouble sends PLIs in
    // bursts; forwarding each one turns every burst into a keyframe flood that
    // makes the congestion worse, so at most one request per 700 ms.
    let mut last_kf_req = Instant::now() - Duration::from_secs(60);
    let mut last_dc_msg = String::new();
    let mut gamepad = GamepadFrame::neutral();
    let mut input_seen: Option<Instant> = None;
    // Idle cadence (matches the reference client): while a browser is driving
    // the gamepad send a full report every 16 ms; when nobody is driving it,
    // still send a neutral report about once a second so the console keeps the
    // virtual controller alive for the foreground game.
    let mut idle_ticks: u32 = 0;
    let mut was_input_active = false;
    let mut input_frames = 0u64;

    let started = Instant::now();
    let mut vf = 0u64;
    let mut af = 0u64;
    let mut vb = 0u64;
    let mut ab = 0u64;
    let mut keyframes = 0u64;
    let mut connected = false;
    let mut handshake = false;
    let mut buf = vec![0u8; 65536];
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut input_tick = tokio::time::interval(Duration::from_millis(16));
    input_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_print = Instant::now();
    loop {
        let deadline = loop {
            match rtc.poll_output().map_err(|e| anyhow!("{e}"))? {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => {
                    if t.destination.ip() == xbox_ip {
                        let _ = udp.send_to(&t.contents, t.destination).await;
                    }
                }
                Output::Event(ev) => match ev {
                    Event::Connected => {
                        connected = true;
                        println!("WEBRTC_CONNECTED seconds={:.2}", started.elapsed().as_secs_f64());
                    }
                    Event::IceConnectionStateChange(s) => println!("ICE {:?}", s),
                    Event::ChannelOpen(id, label) => {
                        println!("CHANNEL {}", label);
                        if label == "message" {
                            write_dc(&mut rtc, Some(id), &protocol::Handshake::new());
                        }
                    }
                    Event::ChannelData(data) => {
                        let parsed = protocol::parse_message(&data.data);
                        if let InboundMsg::Unknown = &parsed {
                            if Some(data.id) == message {
                                if let Ok(text) = std::str::from_utf8(&data.data) {
                                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
                                        let ty = v.get("type").or_else(|| v.get("Type")).and_then(|x| x.as_str()).unwrap_or("");
                                        let target = v.get("target").and_then(|x| x.as_str()).unwrap_or("");
                                        let key = format!("{ty} {target}");
                                        if key != last_dc_msg {
                                            last_dc_msg = key;
                                            let preview: String = text.chars().take(160).collect();
                                            println!("DC_MSG {}", preview.replace('\n', " "));
                                        }
                                    }
                                }
                            }
                        }
                        match parsed {
                        InboundMsg::HandshakeAck if !handshake => {
                            handshake = true;
                            println!("XBOX_HANDSHAKE_ACK");
                            write_dc(&mut rtc, control, &protocol::control_authorization());
                            // Keep the virtual gamepad added for the whole session.
                            // The reference client sends gamepadChanged(added=true)
                            // once here and never removes it.
                            write_dc(&mut rtc, control, &protocol::gamepad_changed());
                            let bytes = xsx_native::rtc::input::encode_client_metadata(input_seq, started.elapsed().as_secs_f64() * 1000.0);
                            input_seq = input_seq.wrapping_add(1);
                            if let Some(id) = input {
                                if let Some(mut ch) = rtc.channel(id) {
                                    let _ = ch.write(true, &bytes);
                                }
                            }
                            println!("CLIENT_METADATA_SENT_AFTER_AUTH");
                            for m in protocol::config_messages_for(uuid, stream_w, stream_h) {
                                write_dc(&mut rtc, message, &m);
                            }
                            write_dc(&mut rtc, control, &protocol::keyframe_request());
                            last_kf_req = Instant::now();
                        }
                        InboundMsg::ServerDisconnect(protocol::DisconnectReason::WarningForBeingIdle { seconds_until_kick }) => {
                            println!("XBOX_IDLE_WARNING seconds={seconds_until_kick}");
                            // Micro-pulse then recentre: keeps the session alive
                            // without registering as intentional input in games.
                            let ts = started.elapsed().as_secs_f64() * 1000.0;
                            for frame in [GamepadFrame::idle_pulse(), GamepadFrame::neutral()] {
                                let bytes = encode_gamepad(&frame, input_seq, ts);
                                input_seq = input_seq.wrapping_add(1);
                                if let Some(id) = input {
                                    if let Some(mut ch) = rtc.channel(id) {
                                        let _ = ch.write(true, &bytes);
                                    }
                                }
                            }
                        }
                        InboundMsg::ServerDisconnect(reason) => bail!("Server disconnected: {:?}", reason),
                        _ => {}
                        }
                    }
                    Event::MediaData(data) => {
                        if data.mid == video_mid {
                            if vf == 0 {
                                println!("VIDEO_CODEC {:?}", data.params.spec().codec);
                            }
                            vf += 1;
                            vb += data.data.len() as u64;
                            if data.is_keyframe() {
                                keyframes += 1;
                            }
                            last_video = Instant::now();
                            let _ = media_tx.send(Media::Video {
                                data: data.data.clone(),
                                time: data.time,
                                params: data.params,
                                keyframe: data.is_keyframe(),
                            });
                            if let Some(out) = relay.as_mut() {
                                out.video(&data)?;
                            }
                        } else {
                            if af == 0 {
                                println!("AUDIO_CODEC {:?}", data.params.spec().codec);
                            }
                            af += 1;
                            ab += data.data.len() as u64;
                            let _ = media_tx.send(Media::Audio {
                                data: data.data.clone(),
                                time: data.time,
                                params: data.params,
                            });
                            if let Some(out) = relay.as_mut() {
                                out.audio(&data)?;
                            }
                        }
                    }
                    _ => {}
                },
            }
        };
        if last_print.elapsed() > Duration::from_secs(5) {
            println!("MEDIA video_frames={} audio_packets={} video_bytes={} audio_bytes={} keyframes={} input_frames={}", vf, af, vb, ab, keyframes, input_frames);
            xsx_native::health::update(
                if vf > 0 && af > 0 { "streaming" } else { "connecting" },
                serde_json::json!({
                    "control_revision": revision,
                    "video_frames": vf,
                    "audio_packets": af,
                    "video_bytes": vb,
                    "audio_bytes": ab,
                    "keyframes": keyframes,
                    "input_frames": input_frames,
                    "elapsed_seconds": started.elapsed().as_secs(),
                    "lan_peer": xbox_ip.to_string()
                }),
            )?;
            last_print = Instant::now();
        }
        if !rtc.is_alive() {
            bail!("WebRTC connection closed");
        }
        if !connected && started.elapsed() > Duration::from_secs(25) {
            bail!("LAN connection timed out");
        }
        if connected && last_video.elapsed() > Duration::from_secs(20) {
            bail!("Video receive watchdog timed out");
        }
        let input_active = |seen: &Option<Instant>| seen.is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
        tokio::select! {
            r = udp.recv_from(&mut buf) => {
                let (n, src) = r?;
                if src.ip() == xbox_ip {
                    let input = Receive::new(Protocol::Udp, src, local, &buf[..n]).map_err(|e| anyhow!("{e}"))?;
                    rtc.handle_input(Input::Receive(Instant::now(), input)).map_err(|e| anyhow!("{e}"))?;
                }
            }
            _ = tokio::time::sleep(deadline.saturating_duration_since(Instant::now())) => {
                rtc.handle_input(Input::Timeout(Instant::now())).map_err(|e| anyhow!("{e}"))?;
            }
            _ = tick.tick() => {
                if let Some(out) = relay.as_mut() {
                    out.tick()?;
                }
                if !connected {
                    if let Ok(candidates) = client.poll_ice_candidates(path).await {
                        for c in candidates {
                            let parts = c.candidate.split_whitespace().collect::<Vec<_>>();
                            if parts.get(4).is_some_and(|v| *v == xbox_ip.to_string()) {
                                if let Ok(c) = Candidate::from_sdp_string(&c.candidate) {
                                    rtc.add_remote_candidate(c);
                                }
                            }
                        }
                    }
                }
                if handshake {
                    if last_kf_req.elapsed() > Duration::from_secs(2) {
                        write_dc(&mut rtc, control, &protocol::keyframe_request());
                        last_kf_req = Instant::now();
                    }
                }
            }
            _ = input_tick.tick() => {
                if handshake {
                    let now_ms = started.elapsed().as_secs_f64() * 1000.0;
                    let frame = if input_active(&input_seen) {
                        was_input_active = true;
                        idle_ticks = 0;
                        gamepad.clone()
                    } else {
                        // Nobody is driving the gamepad: drop any held state so a
                        // closed tab cannot leave a button stuck, and keep the
                        // virtual controller ticking with a neutral report ~1 Hz.
                        if was_input_active {
                            was_input_active = false;
                            gamepad = GamepadFrame::neutral();
                            idle_ticks = IDLE_FRAME_EVERY;
                        }
                        idle_ticks += 1;
                        if idle_ticks < IDLE_FRAME_EVERY {
                            continue;
                        }
                        idle_ticks = 0;
                        GamepadFrame::neutral()
                    };
                    let bytes = encode_gamepad(&frame, input_seq, now_ms);
                    input_seq = input_seq.wrapping_add(1);
                    input_frames += 1;
                    if let Some(id) = input {
                        if let Some(mut ch) = rtc.channel(id) {
                            let _ = ch.write(true, &bytes);
                        }
                    }
                }
            }
            signal = signal_rx.recv() => {
                match signal {
                    Some(Signal::Input(f)) => {
                        gamepad = f;
                        input_seen = Some(Instant::now());
                    }
                    Some(Signal::Keyframe) => {
                        if handshake && last_kf_req.elapsed() > Duration::from_millis(700) {
                            write_dc(&mut rtc, control, &protocol::keyframe_request());
                            last_kf_req = Instant::now();
                        }
                    }
                    None => { tokio::time::sleep(Duration::from_secs(1)).await; }
                }
            }
        }
    }
}
