use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};

use crate::auth::{extract_token_from_auth_header, extract_token_from_query, SessionToken};
use crate::pty::SessionHub;

const INDEX_HTML: &str = include_str!("../web/index.html");
const STYLE_CSS: &str = include_str!("../web/style.css");
const APP_JS: &str = include_str!("../web/app.js");

const TOKEN_PLACEHOLDER: &str = "__POCKET_PTY_TOKEN__";

/// Shared Axum application state.
#[derive(Clone)]
pub struct AppState {
    pub token: SessionToken,
    pub hub: Arc<SessionHub>,
}

/// Builds the Axum router with token authentication enforced on every HTTP and WebSocket route.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/style.css", get(style_handler))
        .route("/app.js", get(script_handler))
        .route("/api/health", get(health_handler))
        .route("/ws", get(ws_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_token,
        ))
        .with_state(state)
}

async fn require_token(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let query_token = extract_token_from_query(req.uri().query());
    let header_token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| extract_token_from_auth_header(Some(v)));

    let candidate = query_token.or(header_token);
    let authorized = candidate.is_some_and(|tok| state.token.verify(tok));

    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::WWW_AUTHENTICATE, "Bearer realm=\"pocket-pty\""),
            ],
            "401 Unauthorized\n",
        )
            .into_response();
    }

    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

async fn index_handler(State(state): State<AppState>) -> Html<String> {
    Html(INDEX_HTML.replace(TOKEN_PLACEHOLDER, state.token.as_str()))
}

async fn style_handler() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    )
}

async fn script_handler() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        APP_JS,
    )
}

#[derive(Serialize)]
struct HealthResponse {
    ok: bool,
    read_only: bool,
    command: String,
}

async fn health_handler(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        read_only: state.hub.is_read_only(),
        command: state.hub.command_display().to_string(),
    })
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.on_upgrade(move |socket| handle_ws_socket(socket, state))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Input { data: String },
    Ping,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum DirectReply {
    Pong,
    Error { message: String },
}

async fn handle_ws_socket(socket: WebSocket, state: AppState) {
    // Subscribe BEFORE snapshotting so no broadcast frames are missed during handoff.
    let mut rx = state.hub.subscribe();
    let init_snapshot = state.hub.snapshot();

    let (mut ws_tx, mut ws_rx) = socket.split();

    if let Ok(init_json) = serde_json::to_string(&init_snapshot) {
        if ws_tx.send(Message::Text(init_json.into())).await.is_err() {
            return;
        }
    }

    let (direct_tx, mut direct_rx) = mpsc::channel::<DirectReply>(32);

    let send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                event = rx.recv() => {
                    match event {
                        Ok(ev) => {
                            if let Ok(json) = serde_json::to_string(&ev) {
                                if ws_tx.send(Message::Text(json.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            // Keep the mobile stream alive even if output briefly burst faster than Wi-Fi.
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                reply = direct_rx.recv() => {
                    match reply {
                        Some(msg) => {
                            if let Ok(json) = serde_json::to_string(&msg) {
                                if ws_tx.send(Message::Text(json.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                        None => break,
                    }
                }
            }
        }
    });

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(text) => {
                if let Ok(parsed) = serde_json::from_str::<ClientMessage>(text.as_str()) {
                    match parsed {
                        ClientMessage::Input { data } => {
                            if let Err(err_msg) = state.hub.write_input(data.as_bytes(), true) {
                                let _ = direct_tx
                                    .send(DirectReply::Error {
                                        message: err_msg.to_string(),
                                    })
                                    .await;
                            }
                        }
                        ClientMessage::Ping => {
                            let _ = direct_tx.send(DirectReply::Pong).await;
                        }
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    send_task.abort();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Mutex;

    use axum::body::Body;
    use http_body_util::BodyExt;
    use tokio::net::TcpListener;
    use tokio_tungstenite::{connect_async, tungstenite};
    use tower::ServiceExt;

    #[derive(Clone, Default)]
    struct SharedBufferWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBufferWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn test_state(read_only: bool) -> (AppState, Arc<Mutex<Vec<u8>>>) {
        let token = SessionToken::from_raw(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        );
        let hub = Arc::new(SessionHub::new(
            "claude".to_string(),
            read_only,
            100,
            30,
            4,
        ));
        let sink = SharedBufferWriter::default();
        let captured = Arc::clone(&sink.0);
        hub.attach_pty(Box::new(sink), None);
        (AppState { token, hub }, captured)
    }

    #[tokio::test]
    async fn enforces_401_unauthorized_on_all_routes_without_valid_token() {
        let (state, _) = test_state(false);
        let app = build_router(state.clone());

        for path in ["/", "/style.css", "/app.js", "/api/health", "/ws"] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "expected 401 without token on {path}"
            );
        }

        // Wrong token must also be rejected.
        let wrong = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/?token=wrongtoken")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

        // Valid query token succeeds and injects token into embedded asset links.
        let valid_uri = format!("/?token={}", state.token.as_str());
        let ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&valid_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let body = ok.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains(&format!("/style.css?token={}", state.token.as_str())));
        assert!(html.contains(&format!("/app.js?token={}", state.token.as_str())));

        // Valid Bearer header also succeeds.
        let bearer = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .header(
                        header::AUTHORIZATION,
                        format!("Bearer {}", state.token.as_str()),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bearer.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn websocket_replays_buffer_streams_output_and_forwards_input() {
        let (state, captured) = test_state(false);
        state.hub.ingest_pty_output(b"Allow bash command? [y/n] ");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone());
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        // Unauthorized WS connection fails with 401.
        let unauth_url = format!("ws://{addr}/ws");
        let err = connect_async(&unauth_url).await.unwrap_err();
        match err {
            tungstenite::Error::Http(resp) => assert_eq!(resp.status(), StatusCode::UNAUTHORIZED),
            other => panic!("expected HTTP 401 error, got {other:?}"),
        }

        // Authorized WS connection receives init frame with ring buffer replay.
        let auth_url = format!("ws://{addr}/ws?token={}", state.token.as_str());
        let (mut ws, _) = connect_async(&auth_url).await.unwrap();

        let first = ws.next().await.unwrap().unwrap();
        let init_val: serde_json::Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
        assert_eq!(init_val["type"], "init");
        assert_eq!(init_val["buffer"], "Allow bash command? [y/n] ");
        assert_eq!(init_val["read_only"], false);

        // Mobile sends Approve ("y\r").
        ws.send(tungstenite::Message::Text(
            r#"{"type":"input","data":"y\r"}"#.into(),
        ))
        .await
        .unwrap();

        // Ping/Pong works.
        ws.send(tungstenite::Message::Text(r#"{"type":"ping"}"#.into()))
            .await
            .unwrap();
        let pong = ws.next().await.unwrap().unwrap();
        let pong_val: serde_json::Value = serde_json::from_str(pong.to_text().unwrap()).unwrap();
        assert_eq!(pong_val["type"], "pong");

        assert_eq!(*captured.lock().unwrap(), b"y\r");

        // Broadcast output reaches mobile client.
        state.hub.ingest_pty_output(b"\r\nApproved!\r\n");
        let out = ws.next().await.unwrap().unwrap();
        let out_val: serde_json::Value = serde_json::from_str(out.to_text().unwrap()).unwrap();
        assert_eq!(out_val["type"], "output");
        assert_eq!(out_val["data"], "\r\nApproved!\r\n");

        server_task.abort();
    }

    #[tokio::test]
    async fn read_only_mode_blocks_mobile_keystrokes_server_side() {
        let (state, captured) = test_state(true);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone());
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let auth_url = format!("ws://{addr}/ws?token={}", state.token.as_str());
        let (mut ws, _) = connect_async(&auth_url).await.unwrap();

        let init = ws.next().await.unwrap().unwrap();
        let init_val: serde_json::Value = serde_json::from_str(init.to_text().unwrap()).unwrap();
        assert_eq!(init_val["read_only"], true);

        ws.send(tungstenite::Message::Text(
            r#"{"type":"input","data":"y\r"}"#.into(),
        ))
        .await
        .unwrap();

        let reply = ws.next().await.unwrap().unwrap();
        let err_val: serde_json::Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
        assert_eq!(err_val["type"], "error");
        assert!(err_val["message"].as_str().unwrap().contains("Read-only"));
        assert!(captured.lock().unwrap().is_empty());

        server_task.abort();
    }

    #[tokio::test]
    async fn end_to_end_real_pty_waiting_alert_and_mobile_approval() {
        use std::time::Duration;

        let token = SessionToken::generate();
        let hub = Arc::new(SessionHub::new(
            "interactive-agent".to_string(),
            false,
            80,
            24,
            1, // 1-second idle threshold for fast deterministic E2E test
        ));

        let command: Vec<String> = if cfg!(windows) {
            vec![
                "powershell.exe".to_string(),
                "-NoProfile".to_string(),
                "-Command".to_string(),
                "$ans = Read-Host 'Allow bash command? [y/n]'; Write-Output ('MOBILE_DECISION:' + $ans)"
                    .to_string(),
            ]
        } else {
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf 'Allow bash command? [y/n] '; read ans; printf 'MOBILE_DECISION:%s\\n' \"$ans\""
                    .to_string(),
            ]
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = AppState {
            token: token.clone(),
            hub: Arc::clone(&hub),
        };
        let router = build_router(state);
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let tick_hub = Arc::clone(&hub);
        let tick_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(100));
            loop {
                interval.tick().await;
                tick_hub.tick_detector();
            }
        });

        let mut session = crate::pty::spawn_pty_session(&command, Arc::clone(&hub), 80, 24)
            .expect("should spawn real interactive PTY command");

        let auth_url = format!("ws://{addr}/ws?token={}", token.as_str());
        let (mut ws, _) = connect_async(&auth_url).await.unwrap();

        let mut saw_waiting = false;
        let mut saw_decision = false;
        let mut saw_exit = false;
        let mut accumulated_output = String::new();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while tokio::time::Instant::now() < deadline && !saw_exit {
            let next_msg = tokio::time::timeout(Duration::from_secs(6), ws.next()).await;
            let Some(Ok(msg)) = next_msg.ok().flatten() else {
                break;
            };
            let Ok(text) = msg.to_text() else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(text) else {
                continue;
            };

            match val["type"].as_str() {
                Some("init") => {
                    if let Some(buf) = val["buffer"].as_str() {
                        accumulated_output.push_str(buf);
                    }
                    if val["waiting_prompt"].is_string() && !saw_waiting {
                        saw_waiting = true;
                        ws.send(tungstenite::Message::Text(
                            r#"{"type":"input","data":"y\r"}"#.into(),
                        ))
                        .await
                        .unwrap();
                    }
                }
                Some("output") => {
                    if let Some(data) = val["data"].as_str() {
                        accumulated_output.push_str(data);
                        if accumulated_output.contains("MOBILE_DECISION:y") {
                            saw_decision = true;
                        }
                    }
                }
                Some("waiting_for_input") => {
                    assert!(
                        val["prompt"]
                            .as_str()
                            .unwrap_or("")
                            .contains("Allow bash command?"),
                        "unexpected prompt payload: {val}"
                    );
                    if !saw_waiting {
                        saw_waiting = true;
                        ws.send(tungstenite::Message::Text(
                            r#"{"type":"input","data":"y\r"}"#.into(),
                        ))
                        .await
                        .unwrap();
                    }
                }
                Some("exit") => {
                    saw_exit = true;
                    assert_eq!(val["code"], 0);
                }
                _ => {}
            }
        }

        let _ = (&mut session.exit_rx).await;
        session.stop_desktop_bridge();
        tick_task.abort();
        server_task.abort();

        assert!(saw_waiting, "expected waiting_for_input event; output={accumulated_output:?}");
        assert!(saw_decision, "expected child to echo MOBILE_DECISION:y; output={accumulated_output:?}");
        assert!(saw_exit, "expected clean exit event");
    }
}
