//! 本地 GSI 接收服务。
//!
//! 用 `axum` 在 `127.0.0.1` 上监听，接收 CS2 推上来的状态 JSON。
//!
//! # 三个设计决定
//!
//! 1. **先回 2xx 再处理**：CS2 对推送超时很敏感，判为失败后会降频甚至停推。
//!    因此 handler 里只做「把 body 塞进通道」，解析放到后台任务。
//! 2. **只绑回环地址**：`127.0.0.1:port`，局域网内的机器无法访问。
//! 3. **端口被占用时自动后移**：最多试 8 个相邻端口，实际端口写回 GSI 配置。

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::Router;
use gm_core::{EngineError, EngineResult};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// 单次推送 body 的上限，防爆内存。
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// 端口自动后移的最大次数。
const MAX_PORT_ATTEMPTS: u16 = 8;

/// GSI 服务的运行状态快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GsiServerStatus {
    /// 实际监听端口。
    pub port: u16,
    /// 已接收的请求数。
    pub requests: u64,
    /// 认证失败次数。
    pub auth_failures: u64,
    /// 解析失败次数。
    pub parse_failures: u64,
    /// 最近一次收到载荷的时刻（毫秒时间戳）。
    pub last_payload_ms: Option<u64>,
    /// 尝试过的端口及失败原因。
    pub attempted_ports: Vec<String>,
}

/// 服务句柄：持有后台任务，drop 时自动停止。
pub struct GsiServerHandle {
    port: u16,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    join: Option<tokio::task::JoinHandle<()>>,
    stats: Arc<ServerStats>,
    attempted_ports: Vec<String>,
}

impl GsiServerHandle {
    /// 实际端口。
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 当前状态快照。
    #[must_use]
    pub fn status(&self) -> GsiServerStatus {
        GsiServerStatus {
            port: self.port,
            requests: self.stats.requests.load(Ordering::Relaxed),
            auth_failures: self.stats.auth_failures.load(Ordering::Relaxed),
            parse_failures: self.stats.parse_failures.load(Ordering::Relaxed),
            last_payload_ms: {
                let v = self.stats.last_payload_ms.load(Ordering::Relaxed);
                if v == 0 {
                    None
                } else {
                    Some(v)
                }
            },
            attempted_ports: self.attempted_ports.clone(),
        }
    }

    /// 主动停止并等待后台任务退出。
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.await;
        }
    }
}

impl Drop for GsiServerHandle {
    fn drop(&mut self) {
        // 尽力通知退出；不阻塞（Drop 里不能 await）
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

#[derive(Default)]
struct ServerStats {
    requests: AtomicU64,
    auth_failures: AtomicU64,
    parse_failures: AtomicU64,
    last_payload_ms: AtomicU64,
}

/// 从 HTTP 提取的原始载荷。
#[derive(Debug, Clone)]
pub struct RawPayload {
    /// 原始 JSON body。
    pub body: String,
    /// 是否来自回环地址（当前总是 `true`，服务只绑 127.0.0.1）。
    pub remote_is_loopback: bool,
}

#[derive(Clone)]
struct AppState {
    tx: mpsc::Sender<RawPayload>,
    token: Option<String>,
    stats: Arc<ServerStats>,
}

/// GSI 服务。
pub struct GsiServer;

impl GsiServer {
    /// 在 `preferred_port`（或其后若干端口）启动服务。
    ///
    /// 返回句柄与「原始载荷」接收端；调用方负责解析载荷。
    ///
    /// # Errors
    /// 连续 `MAX_PORT_ATTEMPTS` 个端口都不可用时返回
    /// [`EngineError::GsiPortUnavailable`]。
    pub async fn start(
        preferred_port: u16,
        token: Option<String>,
    ) -> EngineResult<(GsiServerHandle, mpsc::Receiver<RawPayload>)> {
        let (tx, rx) = mpsc::channel::<RawPayload>(64);
        let stats = Arc::new(ServerStats::default());
        let mut attempted = Vec::new();

        let start = preferred_port.max(1024);

        for offset in 0..MAX_PORT_ATTEMPTS {
            let Some(port) = start.checked_add(offset) else {
                break;
            };
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));

            let listener = match tokio::net::TcpListener::bind(addr).await {
                Ok(l) => l,
                Err(err) => {
                    attempted.push(format!("{port}: {err}"));
                    continue;
                }
            };

            let state = AppState {
                tx: tx.clone(),
                token: token.clone(),
                stats: Arc::clone(&stats),
            };

            let app = Router::new()
                .route("/", post(handle_payload))
                .route("/{*path}", post(handle_payload))
                .with_state(state);

            let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
            let serve_stats = Arc::clone(&stats);

            let join = tokio::spawn(async move {
                let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                });
                if let Err(err) = server.await {
                    // 端口层错误：记录但不再向上传播（句柄已交出）
                    serve_stats.parse_failures.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(error = %err, "GSI 服务退出：{err}");
                }
            });

            return Ok((
                GsiServerHandle {
                    port,
                    shutdown: Some(shutdown_tx),
                    join: Some(join),
                    stats,
                    attempted_ports: attempted,
                },
                rx,
            ));
        }

        Err(EngineError::GsiPortUnavailable {
            start,
            attempts: MAX_PORT_ATTEMPTS as u8,
        })
    }
}

/// 处理一次 GSI 推送。
///
/// 先做认证与体积检查，通过后立刻入队并返回 200——解析在后台进行。
async fn handle_payload(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> StatusCode {
    state.stats.requests.fetch_add(1, Ordering::Relaxed);

    // 认证：配置了 token 就必须带 Bearer
    if let Some(expected) = &state.token {
        let provided = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim);
        if provided != Some(expected.as_str()) {
            state.stats.auth_failures.fetch_add(1, Ordering::Relaxed);
            return StatusCode::UNAUTHORIZED;
        }
    }

    // 体积上限：Content-Length 超限直接拒，避免读进内存
    if let Some(len) = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
    {
        if len > MAX_BODY_BYTES {
            return StatusCode::PAYLOAD_TOO_LARGE;
        }
    }

    let body = match axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES).await {
        Ok(bytes) => match String::from_utf8(bytes.to_vec()) {
            Ok(text) => text,
            Err(_) => {
                state.stats.parse_failures.fetch_add(1, Ordering::Relaxed);
                return StatusCode::BAD_REQUEST;
            }
        },
        Err(_) => {
            state.stats.parse_failures.fetch_add(1, Ordering::Relaxed);
            return StatusCode::PAYLOAD_TOO_LARGE;
        }
    };

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    state.stats.last_payload_ms.store(now_ms, Ordering::Relaxed);

    // 队列满时仍然返回 200：宁可丢一帧，也不能让游戏端判为失败
    let _ = state
        .tx
        .try_send(RawPayload {
            body,
            remote_is_loopback: true,
        })
        .map_err(|_| state.stats.parse_failures.fetch_add(1, Ordering::Relaxed));

    StatusCode::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> reqwest_lite::Client {
        reqwest_lite::Client
    }

    /// 极简 HTTP 客户端，避免为一个测试引入 reqwest 依赖。
    mod reqwest_lite {
        pub struct Client;

        impl Client {
            pub async fn post(&self, url: &str, body: &str, auth: Option<&str>) -> (u16, String) {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};

                let addr = url
                    .trim_start_matches("http://")
                    .trim_end_matches('/')
                    .to_owned();
                let mut stream = tokio::net::TcpStream::connect(&addr)
                    .await
                    .expect("连接失败");
                let auth_header = auth
                    .map(|t| format!("Authorization: Bearer {t}\r\n"))
                    .unwrap_or_default();
                let request = format!(
                    "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{auth_header}Connection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(request.as_bytes()).await.expect("写请求失败");
                let mut response = String::new();
                stream.read_to_string(&mut response).await.expect("读响应失败");
                let status = response
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .and_then(|code| code.parse::<u16>().ok())
                    .unwrap_or(0);
                (status, response)
            }
        }
    }

    const SAMPLE: &str = r#"{"provider":{"name":"CS2","appid":730,"steamid":"76561198000000001"},"player":{"steamid":"76561198000000001","state":{"round_kills":1}},"round":{"phase":"live","phase_started":1}}"#;

    #[tokio::test]
    async fn server_accepts_post_and_forwards_body() {
        let (handle, mut rx) = GsiServer::start(48_100, None).await.expect("启动失败");
        let port = handle.port();

        let (status, _) = client()
            .post(&format!("http://127.0.0.1:{port}"), SAMPLE, None)
            .await;
        assert_eq!(status, 200, "GSI 推送应返回 200");

        let payload = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("等待超时")
            .expect("应收到载荷");
        assert!(payload.body.contains("round_kills"));
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn auth_token_is_enforced() {
        let token = "gm0123456789abcdef";
        let (handle, _rx) = GsiServer::start(48_110, Some(token.to_owned()))
            .await
            .expect("启动失败");
        let port = handle.port();

        let (status, _) = client()
            .post(&format!("http://127.0.0.1:{port}"), SAMPLE, None)
            .await;
        assert_eq!(status, 401, "无 token 应被拒绝");

        let (status, _) = client()
            .post(&format!("http://127.0.0.1:{port}"), SAMPLE, Some("wrong-token"))
            .await;
        assert_eq!(status, 401, "错误 token 应被拒绝");

        let (status, _) = client()
            .post(&format!("http://127.0.0.1:{port}"), SAMPLE, Some(token))
            .await;
        assert_eq!(status, 200, "正确 token 应通过");

        assert_eq!(handle.status().auth_failures, 2);
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn occupied_port_moves_to_next() {
        let (first, _rx1) = GsiServer::start(48_120, None).await.expect("第一次启动失败");
        let blocked = first.port();

        let (second, _rx2) = GsiServer::start(blocked, None).await.expect("应当自动后移");
        assert_ne!(second.port(), blocked, "端口被占用时应换一个");
        assert!(second.port() > blocked);

        second.shutdown().await;
        first.shutdown().await;
    }

    #[tokio::test]
    async fn status_tracks_request_count() {
        let (handle, _rx) = GsiServer::start(48_140, None).await.expect("启动失败");
        let port = handle.port();
        for _ in 0..3 {
            client()
                .post(&format!("http://127.0.0.1:{port}"), SAMPLE, None)
                .await;
        }
        // 稍等，等 handler 计数落定
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(handle.status().requests, 3);
        assert!(handle.status().last_payload_ms.is_some());
        handle.shutdown().await;
    }
}
