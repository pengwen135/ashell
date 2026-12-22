use crate::{
    errors::{AppError, AppResult},
    handlers::ApiResponse,
    service::{
        rdp::{self, files::Start, Create, Envelope, Output, Session, Sharing},
        AppState,
    },
};
use axum::{
    body::Body,
    extract::{
        ws::{Message, WebSocket},
        Path, State, WebSocketUpgrade,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::Semaphore, time::timeout};

type Reply = AppResult<Json<ApiResponse<Value>>>;
static PENDING: Semaphore = Semaphore::const_new(32);

fn control(headers: &HeaderMap, sid: &str) -> AppResult<rdp::Control> {
    let token = headers
        .get("x-rdp-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    rdp::authorized(sid, token)
}

pub async fn capabilities(State(app): State<AppState>) -> Reply {
    Ok(ApiResponse::ok(rdp::capabilities(app.desktop).await))
}

pub async fn create(State(app): State<AppState>, Json(req): Json<Create>) -> Reply {
    Ok(ApiResponse::ok(rdp::create(&app, req).await?))
}

pub async fn close(Path(sid): Path<String>, headers: HeaderMap) -> Reply {
    control(&headers, &sid)?.disconnect().await?;
    Ok(ApiResponse::ok(json!({"closed":true})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Ticket {
    view_id: Option<String>,
    purpose: Option<String>,
    generation: Option<u64>,
}

pub async fn tickets(
    Path(sid): Path<String>,
    headers: HeaderMap,
    Json(req): Json<Ticket>,
) -> Reply {
    let session = control(&headers, &sid)?;
    let handover = match req.purpose.as_deref() {
        Some("handover") if req.generation.is_some() => true,
        None | Some("resume" | "attach") => false,
        _ => {
            return Err(AppError::Forbidden(
                "RDP_INVALID_PURPOSE_OR_GENERATION".into(),
            ))
        }
    };
    let view = req
        .view_id
        .ok_or_else(|| AppError::Forbidden("RDP_INVALID_VIEW".into()))?;
    Ok(ApiResponse::ok(session.ticket(
        view,
        req.generation.unwrap_or(1),
        handover,
    )?))
}

pub async fn sharing(
    Path(sid): Path<String>,
    headers: HeaderMap,
    Json(req): Json<Sharing>,
) -> Reply {
    Ok(ApiResponse::ok(
        control(&headers, &sid)?.sharing(req).await?,
    ))
}

async fn scan(owner: &rdp::Control) -> AppResult<Vec<Value>> {
    let drive = owner.with_drive(Ok)?;
    let entries = tokio::task::spawn_blocking(move || drive.list())
        .await
        .map_err(|_| AppError::User("RDP_FILE_IO".into()))??;
    owner.with_drive(|_| Ok(entries))
}

pub async fn files(Path(sid): Path<String>, headers: HeaderMap) -> Reply {
    let files = scan(&control(&headers, &sid)?).await?;
    Ok(ApiResponse::ok(Value::Array(files)))
}

pub async fn tasks(Path(sid): Path<String>, headers: HeaderMap) -> Reply {
    let tasks = control(&headers, &sid)?.with_drive(|drive| Ok(drive.tasks()))?;
    Ok(ApiResponse::ok(Value::Array(tasks)))
}

pub async fn start(Path(sid): Path<String>, headers: HeaderMap, Json(req): Json<Start>) -> Reply {
    let owner = control(&headers, &sid)?;
    scan(&owner).await?;
    let plan = match req {
        Start::Upload { .. } => owner.with_upload(|drive| drive.prepare(req))?,
        Start::Download { .. } => owner.with_drive(|drive| drive.prepare(req))?,
    };
    Ok(ApiResponse::ok(plan.finish().await?))
}

type Transfer = Path<(String, String)>;

pub async fn cancel(Path((sid, id)): Transfer, headers: HeaderMap) -> Reply {
    Ok(ApiResponse::ok(
        control(&headers, &sid)?.with_drive(|drive| drive.cancel(&id))?,
    ))
}

pub async fn upload(Path((sid, id)): Transfer, headers: HeaderMap, body: Body) -> Reply {
    let upload = control(&headers, &sid)?.with_upload(|drive| drive.begin_upload(id, body))?;
    Ok(ApiResponse::ok(upload.await?))
}

pub async fn download(Path((sid, id)): Transfer, headers: HeaderMap) -> AppResult<Response> {
    let (size, body) = control(&headers, &sid)?
        .with_drive(|drive| drive.begin_download(id))?
        .await?;
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        "application/octet-stream".parse().unwrap(),
    );
    headers.insert(header::CONTENT_DISPOSITION, "attachment".parse().unwrap());
    headers.insert(header::CONTENT_LENGTH, size.into());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    Ok(response)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Attach {
    #[serde(rename = "type")]
    kind: String,
    ticket: String,
    view_id: String,
}

// Always detach on socket loss, timeout, cancellation or send failure.
struct Binding(Arc<Session>, String);
impl Drop for Binding {
    fn drop(&mut self) {
        self.0.detach(&self.1);
    }
}

pub async fn stream(ws: WebSocketUpgrade) -> Response {
    let Ok(permit) = PENDING.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    ws.max_message_size(1024 * 1024).max_frame_size(1024 * 1024)
        .on_upgrade(move |mut ws| async move {
            let Ok(Some(Ok(Message::Text(text)))) = timeout(Duration::from_secs(5),ws.recv()).await else {
                return;
            };
            if text.len() > 1024 {
                return;
            }
            let Ok(first) = serde_json::from_str::<Attach>(&text) else { return };
            if first.kind != "attach" {
                return;
            }
            let Ok((session, key, mut rx)) = rdp::attach(&first.ticket,first.view_id) else { return };
            drop(permit);
            let binding = Binding(session, key);
            let mut start = Instant::now();
            let mut count = 0;
            let mut bytes = 0;
            let mut queued = None;
            loop {
                tokio::select! {
                    output = rx.recv() => {
                        let (message, seq) = match output {
                            Some(Output::Frame(frame)) if !binding.0.canvas_pending(&binding.1, frame.seq) => continue,
                            Some(Output::Frame(frame)) => (Message::Binary(frame.bytes), Some(frame.seq)),
                            Some(Output::Json(event)) if !binding.0.event_current(&binding.1, &event) => continue,
                            Some(Output::Json(event)) if event["type"] == "textPasteReady" => {
                                if !send(&mut ws, Message::Text(event.to_string().into())).await {
                                    break;
                                }
                                binding.0.paste_ready_sent(&binding.1, &event["payload"]);
                                continue;
                            }
                            Some(Output::Json(event)) => (Message::Text(event.to_string().into()), None),
                            None => break,
                        };
                        if !send(&mut ws,message).await {
                            break;
                        }
                        if let Some(seq) = seq {
                            binding.0.delivered(&binding.1, seq);
                        }
                    }
                    _ = binding.0.input_ready(), if queued.is_some() => {
                        let _ = binding.0.input(&binding.1, queued.take().unwrap());
                    }
                    message = ws.recv(), if queued.is_none() => {
                        if start.elapsed() >= Duration::from_secs(1) {
                            start = Instant::now();
                            count = 0;
                            bytes = 0;
                        }
                        count += 1;
                        if count > 1000 {
                            break;
                        }
                        match message {
                            Some(Ok(Message::Text(text))) => {
                                bytes += text.len();
                                if bytes > 2 * 1024 * 1024 {
                                    break;
                                }
                                let Ok(event) = serde_json::from_str::<Envelope>(&text) else { break };
                                // Evaluate paste decisions at receipt. An early commit
                                // cannot wait for Ready, and cancellation has reserved room.
                                if event.paste_decision() {
                                    let _ = binding.0.input(&binding.1, event);
                                } else {
                                    queued = Some(event);
                                }
                            }
                            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                            _ => break,
                        }
                    }
                }
            }
        })
}

async fn send(ws: &mut WebSocket, message: Message) -> bool {
    matches!(
        timeout(Duration::from_secs(10), ws.send(message)).await,
        Ok(Ok(()))
    )
}
