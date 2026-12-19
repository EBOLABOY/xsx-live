(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const video = $('video');
  const statusEl = $('status');
  const statsEl = $('stats');
  const BTN = { NEXUS: 2, MENU: 4, VIEW: 8, A: 16, B: 32, X: 64, Y: 128, UP: 256, DOWN: 512, LEFT: 1024, RIGHT: 2048, LB: 4096, RB: 8192, LS: 16384, RS: 32768 };
  const PAD_MAP = { 0: BTN.A, 1: BTN.B, 2: BTN.X, 3: BTN.Y, 4: BTN.LB, 5: BTN.RB, 8: BTN.VIEW, 9: BTN.MENU, 10: BTN.LS, 11: BTN.RS, 12: BTN.UP, 13: BTN.DOWN, 14: BTN.LEFT, 15: BTN.RIGHT, 16: BTN.NEXUS };
  const KEY_BTN = { KeyJ: BTN.A, KeyK: BTN.B, KeyU: BTN.X, KeyI: BTN.Y, KeyQ: BTN.LB, KeyE: BTN.RB, KeyV: BTN.VIEW, KeyM: BTN.MENU, KeyT: BTN.UP, KeyG: BTN.DOWN, KeyF: BTN.LEFT, KeyH: BTN.RIGHT };
  const KEY_AXIS = { KeyA: 'lx-', KeyD: 'lx+', KeyW: 'ly-', KeyS: 'ly+', ArrowLeft: 'rx-', ArrowRight: 'rx+', ArrowUp: 'ry-', ArrowDown: 'ry+' };
  const PREVENT = new Set(['Space', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'KeyW', 'KeyA', 'KeyS', 'KeyD', 'KeyT', 'KeyG', 'KeyF', 'KeyH']);

  // Stream quality: auto = phone/tablet 720p, desktop 1080p.
  const Q_KEY = 'xsx_q';
  const Q_LABEL = { auto: '自动', high: '高清 1080p', medium: '均衡 720p', low: '流畅 720p' };
  const Q_ORDER = ['auto', 'high', 'medium', 'low'];
  let quality = (() => {
    try { const q = localStorage.getItem(Q_KEY); return Q_LABEL[q] ? q : 'auto'; } catch (_) { return 'auto'; }
  })();
  function updateQualityBtn() {
    const b = $('quality');
    if (b) b.textContent = '画质：' + Q_LABEL[quality];
  }

  let pc = null, dc = null, inputOpen = false, connected = false, destroyed = false;
  let lastStats = null, lastBytes = 0, lastPacketsLost = 0, lastTs = 0;
  let mouseDx = 0, mouseDy = 0, locked = false, kicked = false;
  const keys = Object.create(null);
  const clientId = (globalThis.crypto && typeof crypto.randomUUID === 'function')
    ? crypto.randomUUID()
    : (Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 10));
  let byeSent = false;
  function sendBye() {
    if (byeSent) return;
    byeSent = true;
    try {
      fetch('/play/bye', { method: 'POST', headers: { 'X-Play-Client': clientId }, credentials: 'same-origin', keepalive: true }).catch(() => {});
    } catch (_) {}
  }

  function setStatus(text, cls) { statusEl.textContent = text; statusEl.className = cls || ''; }

  function waitIce(p, timeoutMs) {
    return new Promise((resolve) => {
      if (p.iceGatheringState === 'complete') return resolve();
      const done = () => { p.removeEventListener('icegatheringstatechange', on); resolve(); };
      const on = () => { if (p.iceGatheringState === 'complete') done(); };
      p.addEventListener('icegatheringstatechange', on);
      setTimeout(done, timeoutMs);
    });
  }

  async function connect() {
    if (pc) { try { pc.close(); } catch (_) {} }
    kicked = false;
    inputOpen = false; connected = false; lastBytes = 0; lastPacketsLost = 0; lastTs = 0;
    setStatus('正在建立 WebRTC…', 'warn');
    pc = new RTCPeerConnection({ iceServers: [] });
    const vtx = pc.addTransceiver('video', { direction: 'recvonly' });
    const atx = pc.addTransceiver('audio', { direction: 'recvonly' });
    try {
      const vc = RTCRtpReceiver.getCapabilities('video');
      if (vc) { const h264 = vc.codecs.filter((c) => c.mimeType === 'video/H264'); if (h264.length) vtx.setCodecPreferences(h264); }
      const ac = RTCRtpReceiver.getCapabilities('audio');
      if (ac) { const opus = ac.codecs.filter((c) => c.mimeType === 'audio/opus'); if (opus.length) atx.setCodecPreferences(opus); }
    } catch (_) {}
    dc = pc.createDataChannel('input', { ordered: false, maxRetransmits: 0 });
    dc.onopen = () => { inputOpen = true; refreshStatus(); };
    dc.onclose = () => { inputOpen = false; refreshStatus(); };
    dc.onmessage = async (ev) => {
      try {
        let text = ev.data;
        if (typeof text !== 'string') {
          text = (text instanceof Blob) ? await text.text() : new TextDecoder().decode(text);
        }
        const m = JSON.parse(text);
        if (m && m.type === 'replaced') {
          kicked = true;
          setStatus('连接已被新连接接管', 'warn');
          try { pc && pc.close(); } catch (_) {}
        }
      } catch (_) {}
    };
    const remoteStream = new MediaStream();
    pc.ontrack = (ev) => {
      if (!remoteStream.getTracks().some((t) => t.id === ev.track.id)) remoteStream.addTrack(ev.track);
      if (video.srcObject !== remoteStream) video.srcObject = remoteStream;
      video.play().catch(() => {});
    };
    pc.onconnectionstatechange = () => {
      connected = pc.connectionState === 'connected';
      if (kicked) return;
      if (pc.connectionState === 'failed' || pc.connectionState === 'disconnected' || pc.connectionState === 'closed') {
        setStatus('连接已断开：' + pc.connectionState, 'bad');
      } else refreshStatus();
    };
    try {
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      await waitIce(pc, 1500);
      const resp = await fetch('/play/offer', {
        method: 'POST',
        headers: { 'Content-Type': 'application/sdp', 'X-Play-Client': clientId, 'X-Play-Quality': quality },
        credentials: 'same-origin',
        body: pc.localDescription.sdp,
      });
      if (!resp.ok) {
        const msg = await resp.text();
        if (resp.status === 409) { setStatus(msg, 'warn'); }
        else { setStatus('协商失败：' + msg, 'bad'); }
        return;
      }
      const answer = await resp.text();
      await pc.setRemoteDescription({ type: 'answer', sdp: answer });
      refreshStatus();
    } catch (e) {
      setStatus('连接出错：' + e, 'bad');
    }
  }

  function refreshStatus() {
    if (!pc) return;
    const s = pc.connectionState;
    if (s === 'connected') {
      if (video.videoWidth > 0) setStatus('已连接 · 正在游玩', 'ok');
      else setStatus('已连接 · 等待 Xbox 画面…', 'warn');
    } else if (s === 'connecting' || s === 'new') setStatus('正在建立 WebRTC…', 'warn');
  }

  function deadzone(v, dz) {
    const a = Math.abs(v);
    if (a < dz) return 0;
    return Math.sign(v) * Math.min(1, (a - dz) / (1 - dz));
  }
  function axis(v) { return Math.max(-32767, Math.min(32767, Math.round(v * 32767))); }

  function buildInput() {
    let b = 0, lx = 0, ly = 0, rx = 0, ry = 0, lt = 0, rt = 0;
    const pads = navigator.getGamepads ? navigator.getGamepads() : [];
    let pad = null;
    for (const p of pads) { if (p && p.connected) { pad = p; break; } }
    if (pad) {
      for (const [idx, bit] of Object.entries(PAD_MAP)) {
        const btn = pad.buttons[Number(idx)];
        if (btn && (btn.pressed || btn.value > 0.5)) b |= bit;
      }
      const lv = pad.buttons[6], rv = pad.buttons[7];
      lt = Math.round((lv ? lv.value : 0) * 65535);
      rt = Math.round((rv ? rv.value : 0) * 65535);
      lx = axis(deadzone(pad.axes[0] || 0, 0.08));
      ly = axis(deadzone(pad.axes[1] || 0, 0.08));
      rx = axis(deadzone(pad.axes[2] || 0, 0.08));
      ry = axis(deadzone(pad.axes[3] || 0, 0.08));
    }
    for (const [code, bit] of Object.entries(KEY_BTN)) if (keys[code]) b |= bit;
    if (keys.KeyZ) lt = 65535;
    if (keys.KeyC) rt = 65535;
    let kx = 0, ky = 0, krx = 0, kry = 0;
    for (const [code, dir] of Object.entries(KEY_AXIS)) {
      if (!keys[code]) continue;
      if (dir === 'lx-') kx -= 1; else if (dir === 'lx+') kx += 1;
      else if (dir === 'ly-') ky -= 1; else if (dir === 'ly+') ky += 1;
      else if (dir === 'rx-') krx -= 1; else if (dir === 'rx+') krx += 1;
      else if (dir === 'ry-') kry -= 1; else if (dir === 'ry+') kry += 1;
    }
    if (kx || ky) { lx = axis(kx); ly = axis(ky); }
    if (krx || kry) { rx = axis(krx); ry = axis(kry); }
    if (locked) {
      const mrx = Math.max(-1, Math.min(1, mouseDx / 18));
      const mry = Math.max(-1, Math.min(1, mouseDy / 18));
      if (mrx || mry) { rx = axis(mrx); ry = axis(mry); }
      mouseDx = 0; mouseDy = 0;
      if (mouseState.left) rt = 65535;
      if (mouseState.right) lt = 65535;
    }
    if (touchOn) {
      b |= touchState.buttons;
      if (touchState.lx || touchState.ly) { lx = touchState.lx; ly = touchState.ly; }
      if (touchState.rx || touchState.ry) { rx = touchState.rx; ry = touchState.ry; }
      if (touchState.lt) lt = Math.max(lt, touchState.lt);
      if (touchState.rt) rt = Math.max(rt, touchState.rt);
    }
    return { b, lx, ly, rx, ry, lt, rt };
  }
  const mouseState = { left: false, right: false };

  setInterval(() => {
    if (!dc || dc.readyState !== 'open') return;
    if (dc.bufferedAmount > 2048) return;
    try { dc.send(JSON.stringify(buildInput())); } catch (_) {}
  }, 16);

  setInterval(async () => {
    if (!pc || pc.connectionState !== 'connected') return;
    try {
      const report = await pc.getStats();
      let out = { fps: 0, kbps: 0, loss: 0, rtt: null, w: video.videoWidth, h: video.videoHeight };
      report.forEach((s) => {
        if (s.type === 'inbound-rtp' && s.kind === 'video') {
          out.fps = Math.round(s.framesPerSecond || 0);
          out.loss = s.packetsLost || 0;
          out.w = s.frameWidth || out.w; out.h = s.frameHeight || out.h;
          const now = performance.now();
          if (lastTs && s.bytesReceived >= lastBytes) out.kbps = Math.round(((s.bytesReceived - lastBytes) * 8) / (now - lastTs));
          lastBytes = s.bytesReceived; lastTs = now;
        }
        if (s.type === 'candidate-pair' && s.state === 'succeeded' && (s.nominated || s.selected)) {
          if (typeof s.currentRoundTripTime === 'number') out.rtt = Math.round(s.currentRoundTripTime * 1000);
        }
      });
      refreshStatus();
      const pad = navigator.getGamepads ? Array.from(navigator.getGamepads()).find((p) => p && p.connected) : null;
      statsEl.textContent =
        `画面 ${out.w}×${out.h} · ${out.fps} fps · ${out.kbps} kbps · 画质 ${Q_LABEL[quality]}\n` +
        `丢包 ${out.loss} · RTT ${out.rtt === null ? '—' : out.rtt + ' ms'} · 输入 ${pad ? '手柄' : (touchOn ? '虚拟按键' : '键盘')}${locked ? '+鼠标' : ''}${inputOpen ? '' : '（通道未开）'}`;
    } catch (_) {}
  }, 1000);

  window.addEventListener('keydown', (e) => {
    keys[e.code] = true;
    if (PREVENT.has(e.code)) e.preventDefault();
  });
  window.addEventListener('keyup', (e) => { keys[e.code] = false; });
  window.addEventListener('blur', () => { for (const k in keys) keys[k] = false; resetTouchState(); });

  // ---- On-screen gamepad (touch / pointer) ----
  const touchLayer = $('touch');
  const touchState = { lx: 0, ly: 0, rx: 0, ry: 0, lt: 0, rt: 0, buttons: 0 };
  const touchHeld = new Map();
  let touchOn = false;

  function recomputeTouchButtons() {
    let bits = 0, lt = 0, rt = 0;
    for (const v of touchHeld.values()) {
      if (v.kind === 'btn') bits |= v.bit;
      else if (v.which === 'lt') lt = 65535; else rt = 65535;
    }
    touchState.buttons = bits; touchState.lt = lt; touchState.rt = rt;
  }
  function resetTouchState() {
    touchHeld.clear();
    touchState.lx = touchState.ly = touchState.rx = touchState.ry = touchState.lt = touchState.rt = touchState.buttons = 0;
    document.querySelectorAll('#touch .down').forEach((el) => el.classList.remove('down'));
    document.querySelectorAll('#touch .stick').forEach((el) => {
      el.classList.remove('active');
      const k = el.querySelector('.knob');
      if (k) k.style.transform = 'translate(-50%,-50%)';
    });
  }
  function setupStick(el, side) {
    const knob = el.querySelector('.knob');
    let pid = null;
    const move = (e) => {
      const r = el.getBoundingClientRect();
      const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
      let dx = (e.clientX - cx) / (r.width * 0.36), dy = (e.clientY - cy) / (r.height * 0.36);
      const len = Math.hypot(dx, dy);
      if (len > 1) { dx /= len; dy /= len; }
      const max = r.width * 0.30;
      knob.style.transform = `translate(calc(-50% + ${dx * max}px), calc(-50% + ${dy * max}px))`;
      const fx = deadzone(dx, 0.12), fy = deadzone(dy, 0.12);
      if (side === 'L') { touchState.lx = axis(fx); touchState.ly = axis(fy); }
      else { touchState.rx = axis(fx); touchState.ry = axis(fy); }
    };
    el.addEventListener('pointerdown', (e) => {
      e.preventDefault(); e.stopPropagation();
      pid = e.pointerId;
      try { el.setPointerCapture(pid); } catch (_) {}
      el.classList.add('active');
      move(e);
    });
    el.addEventListener('pointermove', (e) => { if (pid === null || e.pointerId !== pid) return; e.preventDefault(); move(e); });
    const end = (e) => {
      if (pid === null || e.pointerId !== pid) return;
      pid = null;
      el.classList.remove('active');
      knob.style.transform = 'translate(-50%,-50%)';
      if (side === 'L') { touchState.lx = 0; touchState.ly = 0; } else { touchState.rx = 0; touchState.ry = 0; }
    };
    el.addEventListener('pointerup', end);
    el.addEventListener('pointercancel', end);
    el.addEventListener('lostpointercapture', end);
  }
  setupStick($('stickL'), 'L');
  setupStick($('stickR'), 'R');
  document.querySelectorAll('#touch button[data-btn], #touch button[data-trig]').forEach((el) => {
    const isBtn = el.dataset.btn !== undefined;
    const val = isBtn ? Number(el.dataset.btn) : el.dataset.trig;
    el.addEventListener('pointerdown', (e) => {
      e.preventDefault(); e.stopPropagation();
      try { el.setPointerCapture(e.pointerId); } catch (_) {}
      touchHeld.set(e.pointerId, isBtn ? { kind: 'btn', bit: val } : { kind: 'trig', which: val });
      el.classList.add('down');
      recomputeTouchButtons();
    });
    const up = (e) => {
      if (!touchHeld.has(e.pointerId)) return;
      touchHeld.delete(e.pointerId);
      el.classList.remove('down');
      recomputeTouchButtons();
    };
    el.addEventListener('pointerup', up);
    el.addEventListener('pointercancel', up);
    el.addEventListener('lostpointercapture', up);
  });
  function setTouch(on) {
    touchOn = on;
    touchLayer.style.display = on ? 'block' : 'none';
    document.body.classList.toggle('touch-on', on);
    const btn = $('touchbtn');
    btn.textContent = on ? '虚拟按键：开' : '虚拟按键：关';
    btn.classList.toggle('on', on);
    if (!on) resetTouchState();
    try { localStorage.setItem('xsx_touch', on ? '1' : '0'); } catch (_) {}
  }
  $('touchbtn').onclick = () => setTouch(!touchOn);
  $('quality').onclick = () => {
    quality = Q_ORDER[(Q_ORDER.indexOf(quality) + 1) % Q_ORDER.length];
    try { localStorage.setItem(Q_KEY, quality); } catch (_) {}
    updateQualityBtn();
    connect();
  };
  updateQualityBtn();
  const savedTouch = (() => { try { return localStorage.getItem('xsx_touch'); } catch (_) { return null; } })();
  const coarse = (window.matchMedia && matchMedia('(pointer: coarse)').matches) ||
    ((navigator.maxTouchPoints || 0) > 0 && window.matchMedia && matchMedia('(hover: none)').matches);
  setTouch(savedTouch !== null ? savedTouch === '1' : coarse);

  document.addEventListener('pointerlockchange', () => {
    locked = document.pointerLockElement === video;
    $('lock').textContent = locked ? '退出鼠标视角' : '鼠标视角';
  });
  document.addEventListener('mousemove', (e) => {
    if (!locked) return;
    mouseDx += e.movementX; mouseDy += e.movementY;
  });
  document.addEventListener('mousedown', (e) => { if (locked) { if (e.button === 0) mouseState.left = true; if (e.button === 2) mouseState.right = true; } });
  document.addEventListener('mouseup', (e) => { if (e.button === 0) mouseState.left = false; if (e.button === 2) mouseState.right = false; });
  document.addEventListener('contextmenu', (e) => { if (locked || touchOn) e.preventDefault(); });

  $('sound').onclick = () => { video.muted = !video.muted; $('sound').textContent = video.muted ? '开启声音' : '静音'; video.play().catch(() => {}); };
  $('fs').onclick = () => { if (document.fullscreenElement) document.exitFullscreen(); else document.documentElement.requestFullscreen().catch(() => {}); };
  $('lock').onclick = () => { if (document.pointerLockElement) document.exitPointerLock(); else { try { const r = video.requestPointerLock(); if (r && r.catch) r.catch(() => {}); } catch (_) {} } };
  $('helpbtn').onclick = () => { const h = $('help'); h.style.display = h.style.display === 'block' ? 'none' : 'block'; };
  $('reconnect').onclick = () => { connect(); };
  video.addEventListener('loadedmetadata', refreshStatus);
  window.addEventListener('pagehide', sendBye);
  window.addEventListener('beforeunload', () => { destroyed = true; sendBye(); try { pc && pc.close(); } catch (_) {} });

  window.__xsx = () => ({ state: pc && pc.connectionState, ice: pc && pc.iceConnectionState, dc: dc && dc.readyState, video: [video.videoWidth, video.videoHeight], touch: touchOn, buttons: touchState.buttons, axes: [touchState.lx, touchState.ly, touchState.rx, touchState.ry], triggers: [touchState.lt, touchState.rt], stats: statsEl.textContent });
  connect();
})();
