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
use std::{convert::Infallible, net::{IpAddr, SocketAddr}, path::PathBuf, sync::{Arc, Mutex as StdMutex}, time::{Duration, Instant}};
use str0m::{Candidate, Event, Input, Output, Rtc};
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::format::{Codec, PayloadParams};
use str0m::media::{MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use tokio::{net::{TcpListener, UdpSocket}, sync::{broadcast, mpsc, oneshot, watch}};
use rustls::ServerConfig;
use rustls_pemfile::{certs, private_key};
use std::{fs::File, io::BufReader};
use tokio_rustls::TlsAcceptor;
use crate::rtc::input::GamepadFrame;

pub const PLAY_PORT: u16 = 8443;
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

#[derive(Clone)]
pub struct PlayHub {
    media: broadcast::Sender<Media>,
    signals: mpsc::Sender<Signal>,
    token: Arc<String>,
    current: Arc<StdMutex<Option<(watch::Sender<bool>, tokio::task::JoinHandle<()>)>>>,
}

impl PlayHub {
    pub fn new(media: broadcast::Sender<Media>, signals: mpsc::Sender<Signal>) -> Self {
        let token = load_token();
        Self { media, signals, token: Arc::new(token), current: Arc::new(StdMutex::new(None)) }
    }

    pub fn token(&self) -> &str { self.token.as_str() }

    /// Accept a browser offer and spawn a play session bound to the local
    /// address the browser reached (so the media socket's source prefix
    /// matches the ingress prefix -> policy routing sends replies out the
    /// same WAN).
    pub async fn offer(&self, sdp: &str, local: SocketAddr) -> Result<String> {
        let ip = match local.ip() {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            other => other,
        };
        let media_addr = SocketAddr::new(ip, PLAY_PORT);
        let old = self.current.lock().unwrap().take();
        if let Some((tx, mut handle)) = old {
            let _ = tx.send(true);
            if tokio::time::timeout(Duration::from_secs(1), &mut handle).await.is_err() {
                handle.abort();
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
        *self.current.lock().unwrap() = Some((shutdown_tx, handle));
        match tokio::time::timeout(Duration::from_secs(5), answer_rx).await {
            Ok(Ok(Ok(answer))) => Ok(answer),
            Ok(Ok(Err(e))) => bail!("{e}"),
            Ok(Err(_)) => bail!("session aborted"),
            Err(_) => bail!("session setup timed out"),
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

async fn serve_conn<S>(stream: S, hub: PlayHub, local: Option<SocketAddr>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let io = TokioIo::new(stream);
    let service = service_fn(move |req| handle(req, hub.clone(), local));
    let mut builder = http1::Builder::new();
    builder.keep_alive(false).max_buf_size(65536);
    let _ = tokio::time::timeout(Duration::from_secs(20), builder.serve_connection(io, service)).await;
}

pub async fn start(hub: PlayHub) -> Result<()> {
    let bind = std::env::var("PLAY_BIND").unwrap_or_else(|_| format!("[::]:{PLAY_PORT}"));
    let listener = TcpListener::bind(&bind).await.context("play listen")?;
    let tls = tls_acceptor();
    println!("PLAY listening={bind} tls={} token_file={}", tls.is_some(), token_path().display());
    tokio::spawn(async move {
        loop {
            let (stream, _peer) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => { tokio::time::sleep(Duration::from_secs(1)).await; continue; }
            };
            let local = stream.local_addr().ok();
            let hub = hub.clone();
            match tls.clone() {
                Some(acceptor) => {
                    tokio::spawn(async move {
                        if let Ok(Ok(s)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await {
                            serve_conn(s, hub, local).await;
                        }
                    });
                }
                None => {
                    tokio::spawn(async move { serve_conn(stream, hub, local).await; });
                }
            }
        }
    });
    Ok(())
}

async fn handle(req: Request<Incoming>, hub: PlayHub, local: Option<SocketAddr>) -> Result<Reply, Infallible> {
    let path = req.uri().path().to_owned();
    if req.method() == Method::GET {
        match path.as_str() {
            "/" | "/index.html" => return Ok(reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)),
            "/play.js" => return Ok(reply(StatusCode::OK, "text/javascript; charset=utf-8", SCRIPT)),
            "/favicon.ico" => return Ok(reply(StatusCode::NO_CONTENT, "image/x-icon", Bytes::new())),
            _ => return Ok(reply(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", "not found")),
        }
    }
    if req.method() != Method::POST || path != "/play/offer" {
        return Ok(reply(StatusCode::METHOD_NOT_ALLOWED, "text/plain; charset=utf-8", "method not allowed"));
    }
    let token = req.headers().get("x-play-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    if token != hub.token() {
        return Ok(reply(StatusCode::FORBIDDEN, "text/plain; charset=utf-8", "bad token"));
    }
    let Some(local) = local else {
        return Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, "text/plain; charset=utf-8", "no local address"));
    };
    let body = match Limited::new(req.into_body(), 65536).collect().await {
        Ok(v) => v.to_bytes(),
        Err(_) => return Ok(reply(StatusCode::PAYLOAD_TOO_LARGE, "text/plain; charset=utf-8", "offer too large")),
    };
    let sdp = match std::str::from_utf8(&body) {
        Ok(v) => v,
        Err(_) => return Ok(reply(StatusCode::BAD_REQUEST, "text/plain; charset=utf-8", "offer not utf-8")),
    };
    match hub.offer(sdp, local).await {
        Ok(answer) => Ok(reply(StatusCode::OK, "application/sdp", answer)),
        Err(e) => {
            println!("PLAY offer failed: {e:#}");
            Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, "text/plain; charset=utf-8", format!("{e:#}")))
        }
    }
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
    let _ = answer_tx.send(Ok(answer.to_sdp_string()));
    println!("PLAY offer accepted media={local} offer_bytes={}", offer_sdp.len());

    let mut video_mid: Option<Mid> = None;
    let mut audio_mid: Option<Mid> = None;
    let mut connected = false;
    let mut await_key = true;
    let mut v_base: Option<MediaTime> = None;
    let mut a_base: Option<MediaTime> = None;
    let mut last_warn = Instant::now() - Duration::from_secs(60);
    let started = Instant::now();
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
                    Event::ChannelOpen(_id, label) => println!("PLAY channel {label}"),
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
                deliver(&mut rtc, &video_mid, &audio_mid, &mut await_key, &mut v_base, &mut a_base, &mut last_warn, m);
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
                    if let Ok(recv) = Receive::new(Protocol::Udp, src, local, &buf[..n]) {
                        rtc.handle_input(Input::Receive(Instant::now(), recv)).map_err(|e| anyhow!("input: {e}"))?;
                    }
                }
            }
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(timeout)) => {
                rtc.handle_input(Input::Timeout(Instant::now())).map_err(|e| anyhow!("timeout: {e}"))?;
            }
            m = media_rx.recv() => {
                match m {
                    Ok(m) => deliver(&mut rtc, &video_mid, &audio_mid, &mut await_key, &mut v_base, &mut a_base, &mut last_warn, m),
                    Err(broadcast::error::RecvError::Lagged(_)) => { await_key = true; let _ = signals.try_send(Signal::Keyframe); }
                    Err(broadcast::error::RecvError::Closed) => {}
                }
            }
            _ = shutdown.changed() => break,
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn deliver(
    rtc: &mut Rtc,
    video_mid: &Option<Mid>,
    audio_mid: &Option<Mid>,
    await_key: &mut bool,
    v_base: &mut Option<MediaTime>,
    a_base: &mut Option<MediaTime>,
    last_warn: &mut Instant,
    media: Media,
) {
    let now = Instant::now();
    match media {
        Media::Video { data, time, params, keyframe } => {
            let Some(mid) = *video_mid else { return; };
            if *await_key {
                if !keyframe { return; }
                *await_key = false;
            }
            let base = *v_base.get_or_insert(time);
            let t = time.saturating_sub(base);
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
            let base = *a_base.get_or_insert(time);
            let t = time.saturating_sub(base);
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
