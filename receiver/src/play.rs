//! Second-leg WebRTC play session (relay -> browser) and input bridge.
//!
//! The receiver keeps its Xbox Remote Play session and fans out the
//! already-depacketized H.264 / Opus frames to one browser peer over a
//! direct WebRTC leg (no RTMP, no FFmpeg, no transcoding).  The browser
//! sends gamepad state back over an unreliable data channel labelled
//! `input`; it is forwarded to the main loop which encodes the 38-byte
//! Xbox input packets on the original input data channel.

use anyhow::{anyhow, bail, Context, Result};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::{Bytes, Incoming}, header, server::conn::http1, service::service_fn, Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::{convert::Infallible, net::{IpAddr, SocketAddr}, path::PathBuf, sync::{Arc, Mutex as StdMutex, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};
use str0m::{Candidate, Event, Input, Output, Rtc};
use str0m::channel::ChannelId;
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::format::{Codec, PayloadParams};
use str0m::media::{MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use tokio::{net::{TcpListener, UdpSocket}, sync::{broadcast, mpsc, oneshot, watch}};
use rustls::ServerConfig;
use rustls_pemfile::{certs, private_key};
use std::{fs::File, io::BufReader};
use tokio_rustls::TlsAcceptor;
use crate::control::ControlState;
use crate::rtc::input::GamepadFrame;
use crate::rtc::protocol::Quality;

pub const PLAY_PORT: u16 = 443;
/// WebRTC media stays on 8443: Chromium ignores remote ICE candidates on
/// UDP port 443 (it treats 443 as HTTPS-only for ICE), so signaling and
/// media must use different ports.
pub const MEDIA_PORT: u16 = 8443;
const REDIRECT_PORT: u16 = 80;
const PAGE: &str = include_str!("play/index.html");
const SCRIPT: &str = include_str!("play/play.js");

/// A media frame broadcast from the Xbox receive loop to every play session.
#[derive(Clone)]
pub enum Media {
    Video { data: Arc<[u8]>, time: MediaTime, params: PayloadParams, keyframe: bool },
    Audio { data: Arc<[u8]>, time: MediaTime, params: PayloadParams },
}

/// Signals from play sessions back into the Xbox receive loop.
pub enum Signal {
    Input(GamepadFrame),
    Keyframe,
}

#[derive(serde::Deserialize)]
struct WireInput {
    #[serde(default)] b: u16,
    #[serde(default)] lx: i16,
    #[serde(default)] ly: i16,
    #[serde(default)] rx: i16,
    #[serde(default)] ry: i16,
    #[serde(default)] lt: u16,
    #[serde(default)] rt: u16,
}

impl WireInput {
    fn into_frame(self) -> GamepadFrame {
        GamepadFrame {
            buttons: self.b,
            left_thumb_x: self.lx,
            left_thumb_y: self.ly,
            right_thumb_x: self.rx,
            right_thumb_y: self.ry,
            left_trigger: self.lt,
            right_trigger: self.rt,
        }
    }
}

fn token_path() -> PathBuf {
    PathBuf::from(std::env::var("STATE_DIR").unwrap_or_else(|_| "/state".into())).join("play_token")
}

fn load_token() -> String {
    if let Ok(t) = std::env::var("PLAY_TOKEN") {
        let t = t.trim().to_owned();
        if !t.is_empty() { return t; }
    }
    let p = token_path();
    if let Ok(s) = std::fs::read_to_string(&p) {
        let s = s.trim().to_owned();
        if s.len() >= 16 { return s; }
    }
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    let t: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let _ = std::fs::write(&p, format!("{t}\n"));
    t
}

type Reply = Response<Full<Bytes>>;

fn reply(status: StatusCode, mime: &str, body: impl Into<Bytes>) -> Reply {
    Response::builder().status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONNECTION, "close")
        .header("X-Content-Type-Options", "nosniff")
        .header("Referrer-Policy", "no-referrer")
        .body(Full::new(body.into())).expect("valid response")
}

struct ActiveSession {
    shutdown: watch::Sender<bool>,
    handle: tokio::task::JoinHandle<()>,
    client: String,
    stopping: Arc<AtomicBool>,
}

/// Why an offer was not accepted.
pub enum OfferError {
    /// Another player is active and busy_guard is enabled.
    Busy,
    Failed(anyhow::Error),
}
impl std::fmt::Display for OfferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OfferError::Busy => write!(f, "busy"),
            OfferError::Failed(e) => write!(f, "{e:#}"),
        }
    }
}

#[derive(Clone)]
pub struct PlayHub {
    media: broadcast::Sender<Media>,
    signals: mpsc::Sender<Signal>,
    token: Arc<String>,
    enable: Arc<dyn Fn() + Send + Sync>,
    control: watch::Receiver<ControlState>,
    quality: watch::Sender<Quality>,
    offer_lock: Arc<tokio::sync::Mutex<()>>,
    current: Arc<StdMutex<Option<ActiveSession>>>,
}

impl PlayHub {
    pub fn new(
        media: broadcast::Sender<Media>,
        signals: mpsc::Sender<Signal>,
        enable: Arc<dyn Fn() + Send + Sync>,
        control: watch::Receiver<ControlState>,
        quality: watch::Sender<Quality>,
    ) -> Self {
        let token = load_token();
        Self {
            media,
            signals,
            token: Arc::new(token),
            enable,
            control,
            quality,
            offer_lock: Arc::new(tokio::sync::Mutex::new(())),
            current: Arc::new(StdMutex::new(None)),
        }
    }

    /// End the active session if it belongs to `client` (sent on pagehide /
    /// unload so a reload frees the slot immediately).
    pub fn bye(&self, client: &str) {
        let g = self.current.lock().unwrap();
        if let Some(a) = g.as_ref() {
            if !a.handle.is_finished() && !client.is_empty() && a.client == client {
                a.stopping.store(true, Ordering::SeqCst);
                let _ = a.shutdown.send(true);
                println!("PLAY bye client={}", &client[..client.len().min(8)]);
            }
        }
    }

    pub fn token(&self) -> &str { self.token.as_str() }

    /// Ask the main loop to enable streaming (idempotent; used so simply
    /// opening the play page starts the Xbox session automatically).
    fn request_enable(&self) { (self.enable)(); }

    /// Accept a browser offer and spawn a play session bound to the local
    /// address the browser reached (so the media socket's source prefix
    /// matches the ingress prefix -> policy routing sends replies out the
    /// same WAN).
    pub async fn offer(
        &self,
        sdp: &str,
        local: SocketAddr,
        client: &str,
        quality: Option<&str>,
        mobile: bool,
        user_agent: &str,
        peer: Option<SocketAddr>,
    ) -> Result<String, OfferError> {
        let _serial = self.offer_lock.lock().await;
        self.request_enable();
        // Resolve the stream quality for this client.  A change is published
        // to the main loop, which restarts the Xbox leg so the SDP bitrate cap
        // and dimensionschanged take effect.
        let resolved = quality
            .and_then(Quality::parse)
            .unwrap_or(Quality::Auto)
            .resolve(mobile);
        let (dw, dh) = resolved.dimensions();
        let profiles = h264_profiles_in_sdp(sdp);
        let ua_short: String = user_agent.chars().take(120).collect();
        println!(
            "PLAY offer client={} peer={:?} mobile={} quality={} dims={}x{} cap_kbps={} h264_offer={:?} ua=\"{}\"",
            &client[..client.len().min(8)],
            peer.map(|p| p.ip().to_string()),
            mobile,
            resolved.label(),
            dw,
            dh,
            resolved.max_bitrate_kbps(),
            profiles,
            ua_short.replace('"', "'")
        );
        let changed = self.quality.send_if_modified(|cur| {
            // Auto resolves to the desktop default, so the first desktop
            // client does not trigger a pointless Xbox-leg restart.
            if cur.resolve(false) != resolved {
                *cur = resolved;
                true
            } else {
                false
            }
        });
        if changed {
            println!("PLAY quality_changed quality={}", resolved.label());
        }
        let ip = match local.ip() {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            other => other,
        };
        let media_port = std::env::var("PLAY_MEDIA_PORT").ok().and_then(|v| v.parse::<u16>().ok()).unwrap_or(MEDIA_PORT);
        let media_addr = SocketAddr::new(ip, media_port);
        let guard = { self.control.borrow().busy_guard };
        let old = {
            let mut g = self.current.lock().unwrap();
            if let Some(a) = g.as_ref() {
                if !a.handle.is_finished() {
                    // Same page reconnecting, a session already shutting down
                    // (pagehide), or guard disabled -> allow replacement.
                    let replaceable = a.client == client || a.stopping.load(Ordering::SeqCst) || !guard;
                    if !replaceable {
                        return Err(OfferError::Busy);
                    }
                }
            }
            g.take()
        };
        if let Some(a) = old {
            if !a.handle.is_finished() {
                let _ = a.shutdown.send(true);
                let mut handle = a.handle;
                if tokio::time::timeout(Duration::from_secs(1), &mut handle).await.is_err() {
                    handle.abort();
                    let _ = handle.await;
                }
            }
        }
        let (answer_tx, answer_rx) = oneshot::channel::<Result<String, String>>();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let media_rx = self.media.subscribe();
        let signals = self.signals.clone();
        let offer_sdp = sdp.to_owned();
        let handle = tokio::spawn(async move {
            if let Err(e) = session(offer_sdp, media_addr, media_rx, signals, shutdown_rx, answer_tx).await {
                println!("PLAY session ended: {e:#}");
            }
        });
        *self.current.lock().unwrap() = Some(ActiveSession {
            shutdown: shutdown_tx,
            handle,
            client: client.to_owned(),
            stopping: Arc::new(AtomicBool::new(false)),
        });
        match tokio::time::timeout(Duration::from_secs(5), answer_rx).await {
            Ok(Ok(Ok(answer))) => Ok(answer),
            Ok(Ok(Err(e))) => Err(OfferError::Failed(anyhow!(e))),
            Ok(Err(_)) => Err(OfferError::Failed(anyhow!("session aborted"))),
            Err(_) => Err(OfferError::Failed(anyhow!("session setup timed out"))),
        }
    }
}

/// Optional TLS: when STATE_DIR/tls/{fullchain.pem,privkey.pem} exist the
/// signaling endpoint is served over HTTPS (secure context is required for
/// the browser Gamepad API and keeps the play token out of plaintext).
fn tls_acceptor() -> Option<TlsAcceptor> {
    let dir = PathBuf::from(std::env::var("STATE_DIR").unwrap_or_else(|_| "/state".into())).join("tls");
    let cert_path = std::env::var("PLAY_TLS_CERT").map(PathBuf::from).unwrap_or_else(|_| dir.join("fullchain.pem"));
    let key_path = std::env::var("PLAY_TLS_KEY").map(PathBuf::from).unwrap_or_else(|_| dir.join("privkey.pem"));
    let cert_file = File::open(&cert_path).ok()?;
    let key_file = File::open(&key_path).ok()?;
    let chain: Vec<_> = certs(&mut BufReader::new(cert_file)).filter_map(|r| r.ok()).collect();
    if chain.is_empty() {
        println!("PLAY tls disabled: no certificates in {}", cert_path.display());
        return None;
    }
    let key = private_key(&mut BufReader::new(key_file)).ok()??;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions().ok()?
        .with_no_client_auth()
        .with_single_cert(chain, key).ok()?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Some(TlsAcceptor::from(Arc::new(cfg)))
}

fn host_no_port(headers: &hyper::HeaderMap) -> Option<String> {
    let raw = headers.get(header::HOST)?.to_str().ok()?.trim().to_ascii_lowercase();
    let host = raw.split(':').next().unwrap_or("").trim_end_matches('.').to_string();
    if host.is_empty() { None } else { Some(host) }
}

/// Phones / tablets: default them to the 720p quality preset (Auto → Medium).
fn is_mobile_ua(ua: &str) -> bool {
    let ua = ua.to_ascii_lowercase();
    ["mobi", "iphone", "ipad", "ipod", "android", "harmonyos", "windows phone"]
        .iter()
        .any(|k| ua.contains(k))
}

/// The H.264 `profile-level-id` values offered in an SDP offer (for logs).
fn h264_profiles_in_sdp(sdp: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in sdp.lines() {
        if let Some(rest) = line.strip_prefix("a=fmtp:") {
            if let Some(pos) = rest.find("profile-level-id=") {
                let val: String = rest[pos + "profile-level-id=".len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_hexdigit())
                    .collect();
                if !val.is_empty() && !out.contains(&val) {
                    out.push(val);
                }
            }
        }
    }
    out
}

/// The client's own ISP as seen from its global IPv6 source address:
/// 2408::/16 = China Unicom, 2409::/16 = China Mobile.
fn client_prefix_label(peer: Option<SocketAddr>) -> Option<&'static str> {
    let ip = match peer?.ip() {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        other => other,
    };
    match ip {
        IpAddr::V6(v6) => match v6.segments()[0] {
            0x2408 => Some("xsx-u"),
            0x2409 => Some("xsx-m"),
            _ => None,
        },
        _ => None,
    }
}

/// Automatic line selection: when the page is opened through the generic
/// name (or through the other ISP's name), bounce the browser to the
/// hostname that resolves to the prefix of the client's own ISP.  That pins
/// signaling, the ICE candidate and the media socket to one WAN uplink.
fn prefix_redirect(headers: &hyper::HeaderMap, path_and_query: &str, peer: Option<SocketAddr>) -> Option<String> {
    let host = host_no_port(headers)?;
    let (label, base) = host.split_once('.')?;
    if !matches!(label, "xsx" | "xsx-u" | "xsx-m") { return None; }
    let want = client_prefix_label(peer)?;
    if label == want { return None; }
    Some(format!("https://{want}.{base}{path_and_query}"))
}

async fn serve_conn<S>(stream: S, hub: PlayHub, local: Option<SocketAddr>, peer: Option<SocketAddr>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let io = TokioIo::new(stream);
    let service = service_fn(move |req| handle(req, hub.clone(), local, peer));
    let mut builder = http1::Builder::new();
    builder.keep_alive(false).max_buf_size(65536);
    let _ = tokio::time::timeout(Duration::from_secs(20), builder.serve_connection(io, service)).await;
}

async fn serve_redirect(stream: tokio::net::TcpStream) {
    let io = TokioIo::new(stream);
    let service = service_fn(|req: Request<Incoming>| async move {
        let host = host_no_port(req.headers()).unwrap_or_else(|| "localhost".into());
        let pq = req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/").to_string();
        let r = Response::builder().status(StatusCode::PERMANENT_REDIRECT)
            .header(header::LOCATION, format!("https://{host}{pq}"))
            .header(header::CONTENT_LENGTH, "0")
            .header(header::CONNECTION, "close")
            .body(Full::new(Bytes::new())).expect("valid redirect");
        Ok::<_, Infallible>(r)
    });
    let mut builder = http1::Builder::new();
    builder.keep_alive(false).max_buf_size(16384);
    let _ = tokio::time::timeout(Duration::from_secs(10), builder.serve_connection(io, service)).await;
}

pub async fn start(hub: PlayHub) -> Result<()> {
    let bind = std::env::var("PLAY_BIND").unwrap_or_else(|_| format!("[::]:{PLAY_PORT}"));
    let listener = TcpListener::bind(&bind).await.context("play listen")?;
    let tls = tls_acceptor();
    println!("PLAY listening={bind} tls={} token_file={}", tls.is_some(), token_path().display());
    let redirect_bind = std::env::var("PLAY_REDIRECT_BIND").unwrap_or_else(|_| format!("[::]:{REDIRECT_PORT}"));
    match TcpListener::bind(&redirect_bind).await {
        Ok(l) => {
            println!("PLAY redirect listening={redirect_bind}");
            tokio::spawn(async move {
                loop {
                    match l.accept().await {
                        Ok((s, _)) => { tokio::spawn(serve_redirect(s)); }
                        Err(_) => { tokio::time::sleep(Duration::from_secs(1)).await; }
                    }
                }
            });
        }
        Err(e) => println!("PLAY redirect disabled bind={redirect_bind}: {e}"),
    }
    tokio::spawn(async move {
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => { tokio::time::sleep(Duration::from_secs(1)).await; continue; }
            };
            let local = stream.local_addr().ok();
            let hub = hub.clone();
            match tls.clone() {
                Some(acceptor) => {
                    tokio::spawn(async move {
                        if let Ok(Ok(s)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await {
                            serve_conn(s, hub, local, Some(peer)).await;
                        }
                    });
                }
                None => {
                    tokio::spawn(async move { serve_conn(stream, hub, local, Some(peer)).await; });
                }
            }
        }
    });
    Ok(())
}

async fn handle(req: Request<Incoming>, hub: PlayHub, local: Option<SocketAddr>, peer: Option<SocketAddr>) -> Result<Reply, Infallible> {
    let path = req.uri().path().to_owned();
    if req.method() == Method::GET {
        match path.as_str() {
            "/" | "/index.html" => {
                if let Some(loc) = prefix_redirect(req.headers(), req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/"), peer) {
                    let mut r = reply(StatusCode::FOUND, "text/plain; charset=utf-8", "");
                    r.headers_mut().insert(header::LOCATION, hyper::header::HeaderValue::from_str(&loc).expect("redirect location"));
                    return Ok(r);
                }
                hub.request_enable();
                let cookie = format!("xsx_play={}; Path=/; Max-Age=31536000; HttpOnly; Secure; SameSite=Strict", hub.token());
                let mut r = reply(StatusCode::OK, "text/html; charset=utf-8", PAGE);
                r.headers_mut().insert(header::SET_COOKIE, hyper::header::HeaderValue::from_str(&cookie).expect("cookie"));
                return Ok(r);
            }
            "/play.js" => return Ok(reply(StatusCode::OK, "text/javascript; charset=utf-8", SCRIPT)),
            "/favicon.ico" => return Ok(reply(StatusCode::NO_CONTENT, "image/x-icon", Bytes::new())),
            _ => return Ok(reply(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", "not found")),
        }
    }
    if req.method() == Method::POST && path == "/play/bye" {
        if !authorized(&req, &hub) {
            return Ok(reply(StatusCode::FORBIDDEN, "text/plain; charset=utf-8", "bad token"));
        }
        let client = req.headers().get("x-play-client").and_then(|v| v.to_str().ok()).unwrap_or("");
        hub.bye(client);
        return Ok(reply(StatusCode::OK, "text/plain; charset=utf-8", "bye"));
    }
    if req.method() != Method::POST || path != "/play/offer" {
        return Ok(reply(StatusCode::METHOD_NOT_ALLOWED, "text/plain; charset=utf-8", "method not allowed"));
    }
    if !authorized(&req, &hub) {
        return Ok(reply(StatusCode::FORBIDDEN, "text/plain; charset=utf-8", "bad token"));
    }
    let Some(local) = local else {
        return Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, "text/plain; charset=utf-8", "no local address"));
    };
    let client = req.headers().get("x-play-client").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    let quality = req.headers().get("x-play-quality").and_then(|v| v.to_str().ok()).map(|s| s.to_owned());
    let ua = req.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    let body = match Limited::new(req.into_body(), 65536).collect().await {
        Ok(v) => v.to_bytes(),
        Err(_) => return Ok(reply(StatusCode::PAYLOAD_TOO_LARGE, "text/plain; charset=utf-8", "offer too large")),
    };
    let sdp = match std::str::from_utf8(&body) {
        Ok(v) => v,
        Err(_) => return Ok(reply(StatusCode::BAD_REQUEST, "text/plain; charset=utf-8", "offer not utf-8")),
    };
    match hub.offer(sdp, local, &client, quality.as_deref(), is_mobile_ua(&ua), &ua, peer).await {
        Ok(answer) => Ok(reply(StatusCode::OK, "application/sdp", answer)),
        Err(OfferError::Busy) => {
            println!("PLAY offer rejected: busy");
            Ok(reply(StatusCode::CONFLICT, "text/plain; charset=utf-8", "正在使用中：有人正在游玩，请稍后再试"))
        }
        Err(OfferError::Failed(e)) => {
            println!("PLAY offer failed: {e:#}");
            Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, "text/plain; charset=utf-8", format!("{e:#}")))
        }
    }
}

// The page is served with an HttpOnly session cookie; the explicit
// X-Play-Token header remains supported for scripted clients.
fn authorized(req: &Request<Incoming>, hub: &PlayHub) -> bool {
    let header_ok = req.headers().get("x-play-token").and_then(|v| v.to_str().ok()) == Some(hub.token());
    let cookie_name = format!("xsx_play={}", hub.token());
    header_ok || req.headers().get_all(header::COOKIE).iter()
        .filter_map(|v| v.to_str().ok())
        .any(|s| s.split(';').any(|p| p.trim() == cookie_name))
}

async fn session(
    offer_sdp: String,
    media_addr: SocketAddr,
    mut media_rx: broadcast::Receiver<Media>,
    signals: mpsc::Sender<Signal>,
    mut shutdown: watch::Receiver<bool>,
    answer_tx: oneshot::Sender<Result<String, String>>,
) -> Result<()> {
    let udp = match UdpSocket::bind(media_addr).await {
        Ok(u) => u,
        Err(e) => {
            let msg = format!("bind {media_addr}: {e}");
            let _ = answer_tx.send(Err(msg.clone()));
            bail!("{msg}");
        }
    };
    let local = udp.local_addr()?;
    let mut rtc = Rtc::new(Instant::now());
    rtc.add_local_candidate(Candidate::host(local, "udp").map_err(|e| anyhow!("candidate: {e}"))?);
    let offer = match SdpOffer::from_sdp_string(&offer_sdp) {
        Ok(o) => o,
        Err(e) => {
            let msg = format!("bad offer: {e}");
            let _ = answer_tx.send(Err(msg.clone()));
            bail!("{msg}");
        }
    };
    let answer: SdpAnswer = match rtc.sdp_api().accept_offer(offer) {
        Ok(a) => a,
        Err(e) => {
            let msg = format!("accept_offer: {e}");
            let _ = answer_tx.send(Err(msg.clone()));
            bail!("{msg}");
        }
    };
    let answer_sdp = answer.to_sdp_string();
    let h264_fmtp: Vec<String> = answer_sdp
        .lines()
        .filter(|l| l.starts_with("a=fmtp:") && l.contains("profile-level-id"))
        .map(|l| l.to_owned())
        .collect();
    let _ = answer_tx.send(Ok(answer_sdp));
    println!("PLAY offer accepted media={local} offer_bytes={} answer_fmtp={:?}", offer_sdp.len(), h264_fmtp);

    let mut video_mid: Option<Mid> = None;
    let mut audio_mid: Option<Mid> = None;
    let mut connected = false;
    let mut await_key = true;
    let mut v_tl = Timeline::default();
    let mut a_tl = Timeline::default();
    let mut last_warn = Instant::now() - Duration::from_secs(60);
    let started = Instant::now();
    let mut last_rx = Instant::now();
    let mut input_channel: Option<ChannelId> = None;
    let mut idle_tick = tokio::time::interval(Duration::from_secs(1));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut buf = vec![0u8; 65536];

    loop {
        if *shutdown.borrow() { break; }
        let timeout = loop {
            match rtc.poll_output().map_err(|e| anyhow!("poll: {e}"))? {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => { let _ = udp.send_to(&t.contents, t.destination).await; }
                Output::Event(ev) => match ev {
                    Event::Connected => {
                        connected = true;
                        last_rx = Instant::now();
                        println!("PLAY connected media={local} after={:.2}s", started.elapsed().as_secs_f64());
                        let _ = signals.try_send(Signal::Keyframe);
                    }
                    Event::IceConnectionStateChange(s) => println!("PLAY ice {s:?}"),
                    Event::MediaAdded(ma) => {
                        println!("PLAY media mid={:?} kind={:?} dir={:?}", ma.mid, ma.kind, ma.direction);
                        match ma.kind {
                            MediaKind::Video => video_mid = Some(ma.mid),
                            MediaKind::Audio => audio_mid = Some(ma.mid),
                        }
                    }
                    Event::ChannelOpen(id, label) => {
                        println!("PLAY channel {label}");
                        if label == "input" { input_channel = Some(id); }
                    }
                    Event::ChannelData(cd) => {
                        if let Ok(input) = serde_json::from_slice::<WireInput>(&cd.data) {
                            let _ = signals.try_send(Signal::Input(input.into_frame()));
                        }
                    }
                    Event::KeyframeRequest(_) => { let _ = signals.try_send(Signal::Keyframe); }
                    Event::Closed => bail!("closed by peer"),
                    _ => {}
                }
            }
        };
        if !rtc.is_alive() { break; }
        if !connected && started.elapsed() > Duration::from_secs(20) { bail!("ICE timeout"); }
        match media_rx.try_recv() {
            Ok(m) => {
                deliver(&mut rtc, &video_mid, &audio_mid, &mut await_key, &mut v_tl, &mut a_tl, &mut last_warn, m);
                continue;
            }
            Err(broadcast::error::TryRecvError::Lagged(_)) => {
                await_key = true;
                let _ = signals.try_send(Signal::Keyframe);
                continue;
            }
            Err(_) => {}
        }
        tokio::select! {
            r = udp.recv_from(&mut buf) => {
                if let Ok((n, src)) = r {
                    last_rx = Instant::now();
                    if let Ok(recv) = Receive::new(Protocol::Udp, src, local, &buf[..n]) {
                        rtc.handle_input(Input::Receive(Instant::now(), recv)).map_err(|e| anyhow!("input: {e}"))?;
                    }
                }
            }
            _ = idle_tick.tick() => {
                if connected && last_rx.elapsed() > Duration::from_secs(15) {
                    println!("PLAY idle timeout media={local} idle={:.1}s", last_rx.elapsed().as_secs_f64());
                    break;
                }
            }
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(timeout)) => {
                rtc.handle_input(Input::Timeout(Instant::now())).map_err(|e| anyhow!("timeout: {e}"))?;
            }
            m = media_rx.recv() => {
                match m {
                    Ok(m) => deliver(&mut rtc, &video_mid, &audio_mid, &mut await_key, &mut v_tl, &mut a_tl, &mut last_warn, m),
                    Err(broadcast::error::RecvError::Lagged(_)) => { await_key = true; let _ = signals.try_send(Signal::Keyframe); }
                    Err(broadcast::error::RecvError::Closed) => {}
                }
            }
            _ = shutdown.changed() => {
                // Tell the browser it was replaced so it closes its peer
                // connection and stops sending UDP packets to this port.
                if let Some(mut ch) = input_channel.and_then(|id| rtc.channel(id)) {
                    // Text frame (binary=false) so the page receives a string.
                    let written = ch.write(false, br#"{"type":"replaced"}"#);
                    println!("PLAY notify replaced client written={:?}", written.is_ok());
                    for _ in 0..8 {
                        match rtc.poll_output() {
                            Ok(Output::Transmit(t)) => { let _ = udp.send_to(&t.contents, t.destination).await; }
                            Ok(Output::Event(_)) => continue,
                            _ => break,
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                break;
            }
        }
    }
    Ok(())
}

/// Monotonic outgoing media timeline.  The Xbox leg can be restarted while a
/// browser stays connected (quality switch, session reconnect); the new source
/// session starts with unrelated RTP timestamps, so map each source onto one
/// continuous timeline and report when the source restarted.
struct Timeline {
    base: Option<MediaTime>,
    last: MediaTime,
}

impl Default for Timeline {
    fn default() -> Self {
        Self { base: None, last: MediaTime::ZERO }
    }
}

impl Timeline {
    /// Returns (mapped_time, source_restarted).
    fn map(&mut self, time: MediaTime) -> (MediaTime, bool) {
        match self.base {
            None => {
                self.base = Some(time);
                self.last = MediaTime::ZERO;
                (MediaTime::ZERO, true)
            }
            Some(base) => {
                let t = time.saturating_sub(base);
                let jumped = time < base
                    || t + MediaTime::from_secs(1) < self.last
                    || t > self.last + MediaTime::from_secs(5);
                if jumped {
                    self.base = Some(time);
                    self.last = self.last + MediaTime::from_secs(1);
                    (self.last, true)
                } else {
                    self.last = t;
                    (t, false)
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver(
    rtc: &mut Rtc,
    video_mid: &Option<Mid>,
    audio_mid: &Option<Mid>,
    await_key: &mut bool,
    v_tl: &mut Timeline,
    a_tl: &mut Timeline,
    last_warn: &mut Instant,
    media: Media,
) {
    let now = Instant::now();
    match media {
        Media::Video { data, time, params, keyframe } => {
            let Some(mid) = *video_mid else { return; };
            let (t, restarted) = v_tl.map(time);
            if restarted { *await_key = true; }
            if *await_key {
                if !keyframe { return; }
                *await_key = false;
            }
            let Some(w) = rtc.writer(mid) else { return; };
            let pt = w.match_params(params)
                .or_else(|| w.payload_params().find(|p| matches!(p.spec().codec, Codec::H264)).map(|p| p.pt()));
            let Some(pt) = pt else {
                if now.duration_since(*last_warn) > Duration::from_secs(10) {
                    println!("PLAY no video pt negotiated");
                    *last_warn = now;
                }
                return;
            };
            if let Err(e) = w.write(pt, now, t, data) {
                if now.duration_since(*last_warn) > Duration::from_secs(10) {
                    println!("PLAY video write: {e}");
                    *last_warn = now;
                }
            }
        }
        Media::Audio { data, time, params } => {
            let Some(mid) = *audio_mid else { return; };
            let (t, _) = a_tl.map(time);
            let Some(w) = rtc.writer(mid) else { return; };
            let pt = w.match_params(params)
                .or_else(|| w.payload_params().find(|p| matches!(p.spec().codec, Codec::Opus)).map(|p| p.pt()));
            let Some(pt) = pt else { return; };
            if let Err(e) = w.write(pt, now, t, data) {
                if now.duration_since(*last_warn) > Duration::from_secs(10) {
                    println!("PLAY audio write: {e}");
                    *last_warn = now;
                }
            }
        }
    }
}
