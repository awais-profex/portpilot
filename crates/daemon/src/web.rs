use anyhow::Result;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{sse, Html, IntoResponse, Response, Sse},
    routing::{get, post},
    Json, Router,
};
use futures::StreamExt;
use portpilot_core::health::HealthStatus;
use portpilot_core::model::{Event, PortEntry, Project};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;

use crate::rpc::KillSignal;
use crate::watcher::SharedState;

const WEBUI_HTML: &str = include_str!("../webui.html");

pub async fn run(port: u16, state: Arc<SharedState>) -> Result<()> {
    let app = Router::new()
        .route("/", get(serve_ui))
        .route("/metrics", get(metrics_text))
        .route("/api/metrics", get(metrics_json))
        .route("/api/ports", get(list_ports))
        .route("/api/ports/:port", get(get_port))
        .route("/api/ports/:port/kill", post(kill_port))
        .route("/api/projects", get(list_projects))
        .route("/api/events", get(sse_events))
        .route("/api/events/history", get(events_history))
        .route("/api/tunnels", get(list_tunnels_http))
        .route("/api/tunnels/start", post(start_tunnel_http))
        .route("/api/tunnels/stop", post(stop_tunnel_http))
        .with_state(state);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("web UI on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn metrics_text(State(state): State<Arc<SharedState>>) -> Response {
    let body = crate::metrics::render(&state).await;
    let mut response = body.into_response();
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static(
            "text/plain; version=0.0.4; charset=utf-8",
        ),
    );
    response
}

async fn metrics_json(State(state): State<Arc<SharedState>>) -> Json<serde_json::Value> {
    Json(crate::metrics::render_json(&state).await)
}

async fn serve_ui() -> Html<&'static str> {
    Html(WEBUI_HTML)
}

async fn list_ports(State(state): State<Arc<SharedState>>) -> Json<Vec<PortEntry>> {
    let mut ports = state.ports.read().await.clone();
    let health = state.health.read().await;
    let tunnels = state.tunnels.read().await;
    for p in &mut ports { p.health = health.get(&p.port).cloned(); p.tunnel = tunnels.get(&p.port).cloned(); }
    Json(ports)
}

async fn get_port(
    State(state): State<Arc<SharedState>>,
    Path(port): Path<u16>,
) -> Response {
    let ports = state.ports.read().await;
    let Some(p) = ports.iter().find(|x| x.port == port) else {
        return (StatusCode::NOT_FOUND, "no listener on that port").into_response();
    };
    let mut e = p.clone();
    e.health = state.health.read().await.get(&port).cloned();
    e.tunnel = state.tunnels.read().await.get(&port).cloned();
    Json(e).into_response()
}

#[derive(serde::Deserialize)]
struct KillBody {
    #[serde(default)]
    force: bool,
}

async fn kill_port(
    State(state): State<Arc<SharedState>>,
    Path(port): Path<u16>,
    Json(body): Json<KillBody>,
) -> Response {
    let ports = state.ports.read().await;
    let Some(entry) = ports.iter().find(|p| p.port == port) else {
        return (StatusCode::NOT_FOUND, "port not found").into_response();
    };
    let Some(pid) = entry.pid else {
        return (StatusCode::BAD_REQUEST, "no pid on that port").into_response();
    };
    let sig = match body.force {
        true => libc::SIGKILL,
        false => libc::SIGTERM,
    };
    let rc = unsafe { libc::kill(pid as i32, sig) };
    if rc == 0 {
        Json(serde_json::json!({ "killed": pid, "port": port })).into_response()
    } else {
        let err = std::io::Error::last_os_error();
        (StatusCode::INTERNAL_SERVER_ERROR, format!("kill failed: {err}")).into_response()
    }
}

async fn list_projects(State(state): State<Arc<SharedState>>) -> Json<Vec<Project>> {
    Json(state.registry.list_projects().unwrap_or_default())
}

async fn sse_events(
    State(state): State<Arc<SharedState>>,
) -> Sse<impl futures::Stream<Item = Result<sse::Event, Infallible>>> {
    let rx = state.events.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|msg| async move {
        match msg {
            Ok(ev) => {
                let data = serde_json::to_string(&ev).ok()?;
                Some(Ok::<_, Infallible>(sse::Event::default().data(data)))
            }
            Err(_) => None,
        }
    });

    Sse::new(stream).keep_alive(
        sse::KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}

async fn events_history(
    State(state): State<Arc<SharedState>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let limit = params.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(100).min(1000);
    match state.event_log.read_recent(limit) {
        Ok(events) => Json(events).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

#[derive(serde::Deserialize)]struct StartTunnelBody{port:u16,#[serde(default)]provider:Option<String>}
#[derive(serde::Deserialize)]struct StopTunnelBody{port:u16}
async fn list_tunnels_http(State(state):State<Arc<SharedState>>)->Json<Vec<portpilot_core::tunnel::TunnelInfo>>{Json(state.tunnels.read().await.values().cloned().collect())}
async fn start_tunnel_http(State(state):State<Arc<SharedState>>,Json(body):Json<StartTunnelBody>)->Response{
 let provider=match portpilot_core::tunnel::pick_provider(body.provider.as_deref()){Ok(p)=>p,Err(e)=>return(StatusCode::BAD_REQUEST,e).into_response()};
 match crate::tunnel::start_tunnel(Arc::clone(&state),body.port,provider).await{Ok(info)=>Json(info).into_response(),Err(e)=>(StatusCode::BAD_REQUEST,e.to_string()).into_response()}
}
async fn stop_tunnel_http(State(state):State<Arc<SharedState>>,Json(body):Json<StopTunnelBody>)->Response{
 match crate::tunnel::stop_tunnel(Arc::clone(&state),body.port).await{Ok(())=>Json(serde_json::json!({"ok":true,"port":body.port})).into_response(),Err(e)=>(StatusCode::NOT_FOUND,e.to_string()).into_response()}
}
