# XSX-Live: Xbox Series X/S 局域网原生画面串流与分发中枢

[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Docker](https://img.shields.io/badge/docker-compose-blue.svg)](docker-compose.yml)
[![Rust](https://img.shields.io/badge/language-Rust-orange.svg)](receiver)

> **极低开销、零转码、2K 60fps 原画** 的 Xbox 局域网 WebRTC 接收器与流媒体中枢。
> 专为 OBS、抖音直播伴侣、局域网流媒体分发设计。

---

## 🌟 项目亮点

* **🚀 原生视频直拷贝（Stream Copy）**：直接从 Xbox WebRTC 媒体流提取 H.264 视频帧无损转封装，**不解码、不重编码、无画质损失**，完全无需 GPU/核显支持。
* **⚡ 极致轻量**：核心接收端采用 Rust 编写（基于 `str0m` WebRTC 协议栈），流媒体采用 C++ (`SRS 6.0`)。待机内存仅约 **20 MB**，满载串流内存仅 **~40 MB**，单核 CPU 占用仅 15% 左右。
* **🎛️ 现代化 Web 控制面板**：提供直观的 Web 管理界面（默认端口 `8099`），支持一键启停串流、断线重连、实时帧率/码率监控与静音画面预览。
* **🎬 丰富的播放与拉流协议**：同时支持 HTTP-FLV、RTMP、以及集成自托管 `mpegts.js` 的低延迟浏览器播放页。
* **🔒 安全与纯局域网传输**：仅在认证与会话协商阶段使用微软官方 API；音视频数据传输强制限定在局域网内，拒绝公网 STUN/TURN 中继。

---

## 📐 架构设计

```
┌────────────────────────┐
│  Xbox Series X / S     │ (192.168.x.x)
│  LAN WebRTC Server     │
└───────────┬────────────┘
            │ 局域网 UDP / SRTP (H.264 2560x1440@60fps + Opus)
            ▼
┌────────────────────────────────────────────────────────┐
│ xsx-receiver (Rust Native + FFmpeg Pipe)               │
│  ├─ WebRTC 信令与解包 (str0m)                          │
│  ├─ H.264 零转码直拷贝 (Stream Copy)                   │
│  ├─ 音频转码 (Opus -> 48kHz AAC 160kbps)               │
│  └─ Web 管理面板 (:8099) & 状态管理                   │
└───────────┬────────────────────────────────────────────┘
            │ 本地 RTMP 推流
            ▼
┌────────────────────────────────────────────────────────┐
│ xsx-media (SRS 6.0 超低延迟流媒体引擎)                 │
│  ├─ RTMP 拉流 (:1935/live/xsx)                         │
│  ├─ HTTP-FLV 拉流 (:8888/live/xsx.flv)                 │
│  └─ 内嵌播放器网页 (:8888/xsx/index.html)              │
└───────────┬────────────────────────────────────────────┘
            │ 局域网拉流
            ▼
┌────────────────────────────────────────────────────────┐
│ 客户端: OBS Studio / 抖音直播伴侣 / 局域网浏览器       │
└────────────────────────────────────────────────────────┘
```

---

## 🚀 快速上手

### 1. 克隆仓库与准备环境

确保已安装 `docker` 和 `docker compose`：

```bash
git clone https://github.com/<YOUR_USER>/xsx-live.git
cd xsx-live
```

复制配置文件并修改：

```bash
cp .env.example .env
```

编辑 `.env` 文件，填入你的 Xbox 局域网 IP 与本机服务 IP：

```ini
# Xbox Series X / S 局域网静态 IP
XBOX_IP=192.168.1.180

# 宿主机绑定 IP (局域网访问设为 0.0.0.0)
BIND_IP=0.0.0.0

# 管理后台监听端口
DASHBOARD_BIND=0.0.0.0:8099

# 客户端访问的 HTTP 流媒体基准地址
MEDIA_HTTP_BASE=http://<YOUR_HOST_IP>:8888

# RTMP 流目标地址
OUTPUT_RTMP=rtmp://127.0.0.1:1935/live/xsx
```

---

### 2. 配置 Xbox 账号认证

Xbox 远程串流需要微软账号授权。将授权凭据放置于 `auth/session.json`：

```bash
cp auth/session.json.example auth/session.json
chmod 700 auth && chmod 600 auth/session.json
```

`auth/session.json` 格式如下：

```json
{
  "client_id": "YOUR_OAUTH_CLIENT_ID",
  "refresh_token": "YOUR_REFRESH_TOKEN"
}
```

> 💡 **提示**：可使用任意标准 Xbox 客户端登录流程（如 `xbox-xcloud-player` 或 `OpenXbox` 项目的登录工具）获取有效的 `refresh_token`。接收端会在启动时自动使用该凭据续期 Token。

---

### 3. 启动服务

```bash
docker compose up -d
```

查看运行状态：

```bash
docker compose ps
docker compose logs -f receiver
```

---

## 🖥️ 管理面板与使用

打开浏览器访问管理页面：
`http://<YOUR_HOST_IP>:8099/`

* **开启串流**：连接已开机的 Xbox，接收画面并推送到流媒体分发服务。
* **停止串流**：结束当前接收会话、停止本地推流，并暂停自动重连。
* **重新连接**：快速重启会话，不重启整个服务。
* **实时监控**：可查看实时分辨率（最高 2560×1440）、实时帧率、码率及已串流时长。
* **画面预览**：按需开启低延迟静音画面预览。

---

## 📺 OBS 与直播伴侣接入

在 **抖音直播伴侣** 或 **OBS Studio** 中添加来源：

1. **方式一：浏览器来源（推荐）**
   * URL: `http://<YOUR_HOST_IP>:8888/xsx/index.html`
   * 分辨率：`1920x1080` 或 `2560x1440` (16:9)
   * 勾选“控制此来源的音频”（如需推游戏原声）
2. **方式二：网络媒体源 / HTTP-FLV**
   * URL: `http://<YOUR_HOST_IP>:8888/live/xsx.flv`
3. **方式三：RTMP 拉流**
   * URL: `rtmp://<YOUR_HOST_IP>:1935/live/xsx`

---

## 🎮 直连 WebRTC 远程游玩（最低延迟 + 输入注入）

除直播用的 RTMP → SRS → HTTP-FLV 链路外，接收端还内置了第二条**点对点 WebRTC 播放链路**：把从 Xbox 收到的 H.264 / Opus 帧**原样**转发给浏览器（不经 FFmpeg、不经 RTMP、不经 SRS、零转封装），浏览器端通过不可靠 DataChannel 回传手柄/键鼠状态，由接收端编码成 38 字节 Xbox 手柄包注入原串流会话。

```
浏览器 ──HTTPS 443 /play/offer──▶ xsx-receiver (:443 TCP 信令 + UDP 8443 WebRTC)
   ▲                                   │  str0m 第二路 WebRTC
   └──── H.264 / Opus 直转 ◀───────────┤  媒体 socket 绑定接入侧本地 GUA
   └──── input DataChannel ───────────▶└─▶ 16ms 节流 → encode_gamepad → Xbox
```

* **一个地址全自动**：直接打开 `https://<YOUR_DOMAIN>/`（标准 443 端口，无需端口、无需 token）。
  * 80 端口自动 301 跳转到 HTTPS；
  * 服务端按客户端源 IPv6 前缀识别运营商（`2408::/16` 联通 → `xsx-u.<domain>`，`2409::/16` 移动 → `xsx-m.<domain>`），自动 302 到对应线路的域名，使信令、ICE 候选与媒体 socket 固定在同一条 WAN 出口（联通接入走联通上传、移动接入走移动上传）；其它运营商/局域网直接就地服务；
  * 信令走标准 HTTPS 443，媒体走 UDP 8443（Chromium 会忽略 UDP 443 的 ICE 候选）；
  * 打开页面即自动开启串流（若处于暂停状态会写入 `control.json` 并唤醒接收端连接 Xbox）；
  * 页面下发 HttpOnly + Secure 会话 Cookie 用于 `/play/offer` 鉴权，脚本客户端仍可用 `X-Play-Token`。
* **HTTPS**：当 `STATE_DIR/tls/fullchain.pem` 与 `privkey.pem` 存在时自动启用 TLS；证书可用 acme.sh 通过 deSEC DNS-01 签发通配符证书并自动续期。
* **输入**：支持浏览器 Gamepad API（需 HTTPS 安全上下文）、键盘映射（WASD 左摇杆、方向键右摇杆、J/K/U/I = A/B/X/Y、Q/E = LB/RB、Z/C = LT/RT、T/G/F/H 十字键、V/M = View/Menu）、鼠标视角（指针锁定，左键 RT、右键 LT）。
  * 虚拟手柄在握手完成后只发送一次 `gamepadChanged(wasAdded=true)` 并**全程保持已添加**，不再发送 `wasAdded=false`（参考实现 `kite` / `xbox-xcloud-player` 亦如此）；旧实现在握手后立即 added→removed→added，并在浏览器输入空闲 1.5 秒时再次移除手柄，会导致 Xbox 桌面/向导仍可操作但游戏内收不到手柄输入。
  * 无浏览器操作时仍以约 1Hz 发送中性 38 字节手柄包（每 62 个 16ms tick 一次），保持虚拟手柄对前台游戏存活；收到 Xbox `WarningForBeingIdle` 时发送 `idle_pulse`（左摇杆 4096）后回中，不再当作断线处理。
  * 注意：如果游戏是在虚拟手柄建立之前就已启动（或从 Quick Resume 恢复），游戏进程可能没有枚举到该虚拟手柄，表现为 Xbox 桌面可操作但游戏内无反应——把游戏**彻底退出后重新启动**即可绑定。
* **画质（码率/分辨率）**：页面“画质”按钮循环切换 `自动 → 高清 1080p → 均衡 720p → 流畅 720p`，记在 `localStorage`，随 `/play/offer` 的 `X-Play-Quality` 头发给服务端。
  * 自动：手机/平板（按 User-Agent 识别）用 720p / 8 Mbps，电脑用 1080p / 15 Mbps；
  * 服务端按所选画质向 Xbox 的 SDP offer 视频段写入 `b=AS` / `b=TIAS` 码率上限，并在 `/streaming/characteristics/dimensionschanged` 里带 `preferredWidth/Height` 与 `supportsCustomResolution:true` 请求对应编码分辨率（参考实现 `kite`）；
  * 画质变化会重启 Xbox 串流会话（约 10~20 秒）使新的码率上限与分辨率生效，浏览器端 WebRTC 会话保持连接，视频时间戳按 `Timeline` 映射为单调连续；
  * 浏览器端关键帧请求（PLI/KeyframeRequest）与 2 秒周期刷新共享 700ms 冷却，避免解码困难时 PLI 风暴引发关键帧洪泛；日志输出 `STREAM_QUALITY`、`PLAY offer … quality=… h264_offer=…`、`PLAY offer accepted … answer_fmtp=…` 便于排查手机端兼容性。
* **虚拟按键（手机/平板）**：页面左下角按钮可随时切换“虚拟按键：开/关”，触屏设备（粗指针）首次打开自动开启，选择记在 `localStorage`。开启后显示屏幕手柄：左/右摇杆（拖动、自动回中）、ABXY、十字键、LT/RT、LB/RB、View/Menu，支持多点触控（可同时推摇杆并按 ABXY），无需额外 App，浏览器直接打开页面即可玩。
* **防误顶（单会话）**：同一时间只允许一个浏览器串流。管理页（8099）的“防误顶”开关对应 `control.json` 的 `busy_guard`（默认开启）：开启时，有人正在游玩期间新的 `/play/offer` 会返回 409 并提示“正在使用中：有人正在游玩，请稍后再试”；关闭后新连接会顶掉当前玩家。页面关闭/刷新时前端会调用 `/play/bye` 立即释放会话，服务端另有 15 秒无流量自动回收，避免残留会话挡住重连。
* **码流直通**：视频直接以 Annex-B H.264 帧交给 str0m 打包，音频为原始 Opus 包；浏览器需支持 H.264 与 Opus（Chrome/Edge/Safari 均可）。
* **媒体回程**：`/play/offer` 根据 TCP 连接的本端地址绑定 UDP 8443 媒体 socket，保证回程从同一 WAN 出口发出。
* **注意**：默认无口令（知道域名即可访问并操控 Xbox）；如需限制访问可在前端增加访问码/反代鉴权。

## ⚙️ 环境变量说明

| 变量名 | 默认值 | 描述 |
| :--- | :--- | :--- |
| `XBOX_IP` | `192.168.1.180` | Xbox 主机的局域网 IP 地址 |
| `BIND_IP` | `0.0.0.0` | SRS 端口在宿主机的监听绑定 IP |
| `DASHBOARD_BIND` | `0.0.0.0:8099` | 管理页面监听 IP 与端口 |
| `MEDIA_HTTP_BASE`| `http://127.0.0.1:8888` | 客户端访问的 HTTP-FLV/Web 播放器根路径 |
| `OUTPUT_RTMP` | `rtmp://127.0.0.1:1935/live/xsx` | 接收器推流至 SRS 的目标 RTMP 地址 |
| `XBOX_AUTH_FILE` | `/auth/session.json` | 容器内认证凭据挂载路径 |
| `STATE_DIR` | `/state` | 容器内状态与控制文件落盘目录（含 `play_token`、`tls/`） |
| `PLAY_BIND` | `[::]:443` | 直连播放/信令监听地址（TCP，媒体复用同端口 UDP） |
| `PLAY_REDIRECT_BIND` | `[::]:80` | HTTP→HTTPS 跳转监听地址 |
| `PLAY_MEDIA_PORT` | `8443` | WebRTC 媒体 UDP 端口（候选端口） |
| `PLAY_TOKEN` | 空（自动生成） | 覆盖 `play_token` 的固定访问令牌 |
| `PLAY_TLS_CERT` / `PLAY_TLS_KEY` | `$STATE_DIR/tls/{fullchain,privkey}.pem` | 覆盖 HTTPS 证书与私钥路径 |

---

## 🛡️ 安全注意事项

* `auth/session.json` 包含你的私有微软凭据，**严禁上传至公开代码库或分享给他人**（`.gitignore` 已默认忽略该文件）。
* 本系统面向安全可信的局域网设计，Web 管理面板与拉流端口未设置复杂的公网登录密码，**请勿将 8099、8888、1935 端口直接映射至公网**。

---

## 📄 License

本项目基于 [MIT License](LICENSE) 开源。协议逆向与信令实现参考了社区优秀的开源项目（如 `DRHATL95/kite` 与 `unknownskl/xbox-xcloud-player`），在此深表感谢。
