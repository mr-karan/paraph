use super::{versions::HistoryApiError, *};
use crate::store::notifications::{Notice, Recipient};
use axum::response::sse::{Event, KeepAlive, Sse};
use std::{collections::BTreeSet, convert::Infallible};
use tokio::sync::{broadcast, mpsc};

use tokio_stream::StreamExt;

pub(super) const STREAM_PATH: &str = "/api/v1/notifications/stream";

pub(super) type Broadcast = broadcast::Sender<(Uuid, String)>;

pub(super) fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/notifications", get(list))
        .route("/api/v1/notifications/unread-count", get(count))
        .route("/api/v1/notifications/{id}/read", post(read))
        .route("/api/v1/notifications/read-all", post(read_all))
        .route(STREAM_PATH, get(stream))
        .route_layer(middleware::from_fn_with_state(state, authorize))
}
async fn authorize(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    mut req: Request,
    next: Next,
) -> Response {
    if ctx
        .api_token
        .as_ref()
        .is_some_and(|token| token.doc_id.is_some() || token.team_id.is_some())
    {
        return server_error_to_response(crate::auth::tokens::scope_denied("notifications"));
    }
    match require_authenticated_user(&ctx, &state.config, &state.store).await {
        Ok(user) => {
            req.extensions_mut().insert(user.id);
            next.run(req).await
        }
        Err(err) => server_error_to_response(err),
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    #[serde(default)]
    unread_only: bool,
    limit: Option<u32>,
    #[serde(default)]
    offset: u32,
}
type Reply = Result<Json<JsonValue>, HistoryApiError>;
async fn list(
    State(s): State<AppState>,
    Extension(uid): Extension<Uuid>,
    Query(q): Query<Page>,
) -> Reply {
    let (items, total, unread) = s
        .store
        .inbox(
            uid,
            q.unread_only,
            q.limit.unwrap_or(50).min(200).into(),
            q.offset.into(),
        )
        .await?;
    Ok(Json(
        json!({"data":{"items":items,"total":total,"unreadCount":unread}}),
    ))
}
async fn count(State(s): State<AppState>, Extension(uid): Extension<Uuid>) -> Reply {
    Ok(Json(
        json!({"data":{"unreadCount":s.store.unread(uid).await?}}),
    ))
}
async fn read(
    State(s): State<AppState>,
    Extension(uid): Extension<Uuid>,
    Path(key): Path<Uuid>,
) -> Reply {
    let ts = s.store.read_notification(uid, key).await?;
    Ok(Json(
        json!({"data":{"id":key,"readAt":crate::store::format_rfc3339_utc(ts),"unreadCount":s.store.unread(uid).await?}}),
    ))
}
async fn read_all(State(s): State<AppState>, Extension(uid): Extension<Uuid>) -> Reply {
    let count = s.store.read_all(uid).await?;
    Ok(Json(json!({"data":{"markedCount":count,"unreadCount":0}})))
}
async fn stream(
    State(s): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(uid): Extension<Uuid>,
) -> Result<Response, HistoryApiError> {
    let mut events = s.notifications.subscribe();
    let mut shutdown = s.room_hub.ws_lifetime.subscribe();
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(8);
    tokio::spawn(async move {
        loop {
            if *shutdown.borrow() {
                break;
            }
            let received = tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = tx.closed() => break,
                received = events.recv() => received,
            };
            // A lagged stream ends so EventSource reconnects and the client refreshes its inbox and count.
            let Ok((recipient, payload)) = received else {
                break;
            };
            if recipient == uid {
                let event = Event::default().event("notification").data(payload);
                if tx.try_send(Ok(event)).is_err() {
                    break;
                }
            }
        }
    });
    // Check at dequeue time so a slow reader cannot drain queued events after logout.
    let session = ctx.session_token_hash;
    let token = ctx.api_token.map(|t| t.hash);
    let dev = s.config.auth.dev_open_access;
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx)
        .then(move |event| {
            let store = s.store.clone();
            let session = session.clone();
            let token = token.clone();
            async move {
                let active = if let Some(hash) = session {
                    matches!(store.lookup_active_session(&hash).await, Ok(Some((user, _))) if user.id == uid)
                } else if let Some(hash) = token {
                    matches!(store.authenticate_token(&hash).await, Ok(Some((owner, token)))
                        if owner == uid && token.team_id.is_none() && token.doc_id.is_none())
                } else {
                    dev && uid == DEFAULT_OWNER_ID
                };
                active.then_some(event)
            }
        })
        .map_while(std::convert::identity);
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}

impl AppState {
    pub(crate) async fn publish(&self, n: Notice<'_>, users: BTreeSet<Uuid>) {
        const SMTP_LIMIT: usize = 25;
        let recipients = match self.store.notify(&n, users).await {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(%err,doc_id=%n.doc.id,kind=n.kind.name(),"failed to publish notification");
                return;
            }
        };
        if self.config.smtp.enabled && recipients.len() > SMTP_LIMIT {
            tracing::warn!(
                recipients = recipients.len(),
                limit = SMTP_LIMIT,
                "truncating SMTP recipients"
            );
        }
        let mut emails = Vec::new();
        for Recipient {
            user,
            email,
            notification,
            unread,
        } in recipients
        {
            let payload = json!({"unreadCount":unread,"notification":notification}).to_string();
            let _ = self.notifications.send((user.0, payload));
            if self.config.smtp.enabled && emails.len() < SMTP_LIMIT {
                emails.push(email);
            }
        }
        let Some(queue) = &self.deliveries else {
            return;
        };
        let job = super::webhooks::Delivery {
            kind: n.kind,
            doc_id: n.doc.id,
            title: n.doc.title.clone(),
            slug: n.doc.slug.clone(),
            actor: n.actor_name.to_owned(),
            target: n.target,
            excerpt: n.excerpt.chars().take(240).collect(),
            emails,
        };
        enqueue(queue, job, &self.room_hub.metrics);
    }
}
fn enqueue(
    queue: &mpsc::Sender<super::webhooks::Delivery>,
    job: super::webhooks::Delivery,
    metrics: &crate::metrics::Metrics,
) {
    if let Err(err) = queue.try_send(job) {
        metrics.deliveries[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match err {
            mpsc::error::TrySendError::Full(_) => {
                tracing::warn!("outbound notification queue full")
            }
            mpsc::error::TrySendError::Closed(_) => {
                tracing::warn!("outbound notification queue closed")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_queue_drops_new_job_and_records_error() {
        let (queue, mut rx) = mpsc::channel(1);
        let metrics = crate::metrics::Metrics::default();
        for title in ["first", "second"] {
            enqueue(
                &queue,
                super::super::webhooks::Delivery {
                    kind: crate::store::notifications::Kind::Mention,
                    doc_id: Uuid::nil(),
                    title: title.into(),
                    slug: String::new(),
                    actor: String::new(),
                    target: String::new(),
                    excerpt: String::new(),
                    emails: vec![],
                },
                &metrics,
            );
        }
        assert_eq!(rx.try_recv().unwrap().title, "first");
        assert!(rx.try_recv().is_err());
        assert_eq!(
            metrics.deliveries[1].load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }
}
