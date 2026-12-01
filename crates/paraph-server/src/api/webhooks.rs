use super::{versions::HistoryApiError, *};
use crate::{
    metrics::Metrics,
    store::{
        notifications::Kind,
        webhooks::{missing, Changes, Hook},
    },
};
use openidconnect::reqwest::{self, Url};
use tokio::sync::mpsc;

pub(super) struct Delivery {
    pub kind: Kind,
    pub doc_id: Uuid,
    pub title: String,
    pub slug: String,
    pub actor: String,
    pub target: String,
    pub excerpt: String,
    pub emails: Vec<String>,
}
impl Delivery {
    fn payload(&self, base: &str, format: &str) -> JsonValue {
        let url = format!("{}/d/{}", base.trim_end_matches('/'), self.slug);
        let text = format!("{}: {} ({})", self.actor, self.title, self.kind.name());
        match format {
            "slack" => {
                let text = text
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                json!({"text":text,"blocks":[{"type":"section","text":{"type":"plain_text","text":text}}]})
            }
            "discord" => {
                json!({"content":text,"embeds":[{"title":self.title,"url":url}],"allowed_mentions":{"parse":[]}})
            }
            _ => {
                json!({"event":self.kind,"docId":self.doc_id,"docTitle":self.title,"actorName":self.actor,"targetId":self.target,"excerpt":self.excerpt,"url":url})
            }
        }
    }
}
fn hmac(key: &[u8], body: &[u8]) -> String {
    let mut block = [0; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key))
    } else {
        block[..key.len()].copy_from_slice(key)
    }
    let inner = Sha256::new()
        .chain_update(block.map(|b| b ^ 0x36))
        .chain_update(body)
        .finalize();
    format!(
        "{:x}",
        Sha256::new()
            .chain_update(block.map(|b| b ^ 0x5c))
            .chain_update(inner)
            .finalize()
    )
}
fn url(raw: &str) -> Result<Url, &'static str> {
    if raw.len() > 2048 {
        return Err("webhook URL exceeds 2048 bytes");
    }
    Url::parse(raw)
        .ok()
        .filter(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.host_str().is_some()
                && u.username().is_empty()
                && u.password().is_none()
                && u.fragment().is_none()
        })
        .ok_or("expected an HTTP(S) URL without credentials or fragment")
}
fn restricted(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.octets()[0] == 0
                || v.is_multicast()
                || matches!(
                    v.octets(),
                    [192, 0, 0, _] | [198, 18..=19, _, _] | [240..=255, _, _, _]
                )
                || (v.octets()[0] == 100 && v.octets()[1] & 192 == 64)
        }
        IpAddr::V6(v) => {
            v.is_loopback()
                || v.is_unspecified()
                || v.is_unique_local()
                || v.is_unicast_link_local()
                || matches!(
                    v.segments(),
                    [0x64, 0xff9b, 0, 0, 0, 0, _, _] | [0x64, 0xff9b, 1, _, _, _, _, _]
                )
                || v.to_ipv4().is_some()
                || v.is_multicast()
        }
    }
}
struct Attempt {
    status: Option<i32>,
    error: Option<&'static str>,
    retry: bool,
}
impl Attempt {
    fn failed(error: &'static str, retry: bool) -> Self {
        Self {
            status: None,
            error: Some(error),
            retry,
        }
    }
}
async fn attempt(
    h: &Hook,
    kind: Kind,
    body: &str,
    delivery: Uuid,
    allow_private: bool,
) -> Result<Attempt, Attempt> {
    let u = url(&h.url).map_err(|e| Attempt::failed(e, false))?;
    let host = u.host_str().unwrap().trim_matches(['[', ']']);
    let mut addresses = tokio::net::lookup_host((host, u.port_or_known_default().unwrap()))
        .await
        .map_err(|_| Attempt::failed("DNS resolution failed", true))?;
    let first = addresses
        .next()
        .ok_or(Attempt::failed("no DNS addresses", true))?;
    if !allow_private && (restricted(first.ip()) || addresses.any(|a| restricted(a.ip()))) {
        return Err(Attempt::failed("private address is prohibited", false));
    }
    drop(addresses);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .resolve(host, first)
        .build()
        .map_err(|_| Attempt::failed("HTTP client unavailable", false))?;
    let ts = time::OffsetDateTime::now_utc().unix_timestamp().to_string();
    let signature = hmac(h.secret.as_bytes(), format!("{ts}.{body}").as_bytes());
    let res = client
        .post(u)
        .header("content-type", "application/json")
        .header("X-Paraph-Event", kind.name())
        .header("X-Paraph-Delivery", delivery.to_string())
        .header("X-Paraph-Timestamp", ts)
        .header("X-Paraph-Signature-256", format!("sha256={signature}"))
        .body(body.to_owned())
        .send()
        .await
        .map_err(|_| Attempt::failed("HTTP request failed", true))?;
    let status = res.status();
    Ok(Attempt {
        status: Some(i32::from(status.as_u16())),
        error: (!status.is_success()).then_some("unsuccessful HTTP response"),
        retry: status.is_server_error(),
    })
}
async fn deliver(
    store: &DbStore,
    config: &Config,
    metrics: &Metrics,
    hook: &Hook,
    d: &Delivery,
) -> Result<Hook, ServerError> {
    let delivery = Uuid::now_v7();
    let body = d.payload(&config.app.public_url, &hook.format).to_string();
    let mut retries = 0;
    let result = loop {
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            attempt(
                hook,
                d.kind,
                &body,
                delivery,
                config.webhooks.allow_private_ips,
            ),
        )
        .await
        .map_or_else(
            |_| Attempt::failed("delivery timed out", true),
            |r| r.unwrap_or_else(|e| e),
        );
        if !result.retry || retries == 2 {
            break result;
        }
        tokio::time::sleep(Duration::from_millis(100 << retries)).await;
        retries += 1;
    };
    metrics.deliveries[usize::from(result.error.is_some())]
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    store
        .hook_result(
            hook.id
                .parse()
                .map_err(|_| ServerError::Storage("invalid webhook id".into()))?,
            result.status,
            result.error,
        )
        .await
}
async fn dispatch(store: DbStore, config: Arc<Config>, metrics: Arc<Metrics>, d: Delivery) {
    match store.hooks(None).await {
        Ok(hooks) => {
            for hook in hooks
                .iter()
                .filter(|h| h.enabled && h.events.contains(&d.kind))
            {
                if let Err(e) = deliver(&store, &config, &metrics, hook, &d).await {
                    tracing::warn!(error=%e,"failed to record webhook delivery")
                }
            }
        }
        Err(e) => tracing::warn!(error=%e,"failed to load webhooks"),
    }
    if config.smtp.enabled {
        for email in &d.emails {
            if let Err(e) = super::smtp::send(
                &config.smtp,
                email,
                &format!("{}: {}\n{}", d.kind.name(), d.title, d.excerpt),
            )
            .await
            {
                tracing::warn!(error=%e,"SMTP delivery failed")
            }
        }
    }
}

pub(super) fn worker(c: &Config, s: &DbStore, hub: &RoomHub) -> mpsc::Sender<Delivery> {
    const CONCURRENCY: usize = 8;
    let (tx, mut rx) = mpsc::channel(256);
    let store = s.clone();
    let config = Arc::new(c.clone());
    let metrics = hub.metrics.clone();
    let mut shutdown = hub.ws_lifetime.subscribe();
    tokio::spawn(async move {
        let mut jobs = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                Some(result) = jobs.join_next(), if !jobs.is_empty() => {
                    if let Err(err) = result {
                        tracing::warn!(%err, "outbound delivery task failed");
                    }
                }
                job = rx.recv(), if jobs.len() < CONCURRENCY => {
                    let Some(job) = job else { break };
                    jobs.spawn(dispatch(store.clone(), config.clone(), metrics.clone(), job));
                }
            }
        }
        jobs.shutdown().await;
    });
    tx
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/admin/webhooks", get(list).post(create))
        .route("/api/v1/admin/webhooks/{id}", patch(update).delete(remove))
        .route("/api/v1/admin/webhooks/{id}/test", post(test))
}
type Reply = Result<Response, HistoryApiError>;
fn validate(c: &mut Changes, create: bool) -> Result<(), HistoryApiError> {
    c.name = c.name.take().map(|name| name.trim().to_owned());
    if let Some(events) = &mut c.events {
        let mut seen = std::collections::HashSet::new();
        events.retain(|event| seen.insert(event.name()));
    }
    if c.name
        .as_ref()
        .is_some_and(|n| n.is_empty() || n.len() > 200)
        || c.events.as_ref().is_some_and(|e| e.is_empty())
        || create
            && (c.name.is_none() || c.url.is_none() || c.format.is_none() || c.events.is_none())
    {
        return Err(versions::invalid(
            "INVALID_WEBHOOK",
            "expected name, URL, format and one to five events",
        ));
    }
    if let Some(raw) = &c.url {
        url(raw).map_err(|e| versions::invalid("INVALID_WEBHOOK", e))?;
    }
    Ok(())
}
async fn audit(
    s: &AppState,
    c: &RequestContext,
    key: Uuid,
    action: &str,
) -> Result<(), ServerError> {
    let user = require_authenticated_user(c, &s.config, &s.store).await?;
    record_audit(
        &s.store,
        Some(user.id),
        None,
        None,
        c.ip_addr.clone(),
        c.user_agent.clone(),
        None,
        action,
        json!({"webhookId":key}),
    )
    .await;
    Ok(())
}
async fn list(State(s): State<AppState>) -> Reply {
    Ok(Json(
        json!({"data":{"items":s.store.hooks(None).await?,"smtpEnabled":s.config.smtp.enabled}}),
    )
    .into_response())
}
async fn create(
    State(s): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    input: Result<Json<Changes>, JsonRejection>,
) -> Reply {
    let mut c = versions::payload(input)?;
    validate(&mut c, true)?;
    let user = require_authenticated_user(&ctx, &s.config, &s.store).await?;
    let key = Uuid::now_v7();
    let secret = format!("whsec_{}", crate::auth::tokens::generate_session_token());
    let hook = s.store.save_hook(key, c, Some((user.id, &secret))).await?;
    audit(&s, &ctx, key, "webhook.created").await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"data":{"webhook":hook,"signingSecret":secret}})),
    )
        .into_response())
}
async fn update(
    State(s): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(key): Path<Uuid>,
    input: Result<Json<Changes>, JsonRejection>,
) -> Reply {
    let mut c = versions::payload(input)?;
    validate(&mut c, false)?;
    let hook = s.store.save_hook(key, c, None).await?;
    audit(&s, &ctx, key, "webhook.updated").await?;
    Ok(Json(json!({"data":{"webhook":hook}})).into_response())
}
async fn remove(
    State(s): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(key): Path<Uuid>,
) -> Reply {
    s.store.delete_hook(key).await?;
    audit(&s, &ctx, key, "webhook.deleted").await?;
    Ok(Json(json!({"data":{"deleted":true}})).into_response())
}
async fn test(
    State(s): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(key): Path<Uuid>,
) -> Reply {
    let hook = s.store.hooks(Some(key)).await?.pop().ok_or_else(missing)?;
    let d = Delivery {
        kind: hook.events.first().copied().unwrap_or(Kind::Mention),
        doc_id: Uuid::nil(),
        slug: String::new(),
        title: "Webhook test".into(),
        actor: "Paraph".into(),
        target: String::new(),
        excerpt: String::new(),
        emails: Vec::new(),
    };
    let hook = deliver(&s.store, &s.config, &s.room_hub.metrics, &hook, &d).await?;
    audit(&s, &ctx, key, "webhook.tested").await?;
    Ok(Json(json!({"data":{"ok":hook.last_error.is_none(),"statusCode":hook.last_status_code,"error":hook.last_error,"webhook":hook}})).into_response())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reserved_destination_ranges() {
        for addr in [
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1:ffff::1",
            "::ffff:169.254.169.254",
            "192.0.0.0",
            "192.0.0.255",
            "198.18.0.0",
            "198.19.255.255",
            "240.0.0.0",
            "255.255.255.254",
        ] {
            assert!(restricted(addr.parse().unwrap()), "{addr}");
        }
        for addr in [
            "64:ff9b:2::1",
            "198.20.0.1",
            "192.0.1.1",
            "2606:4700:4700::1111",
        ] {
            assert!(!restricted(addr.parse().unwrap()), "{addr}");
        }
    }
    #[test]
    fn slack_escapes_mentions() {
        let d = Delivery {
            kind: Kind::Mention,
            doc_id: Uuid::nil(),
            title: "<!channel> & <@U123>".into(),
            slug: String::new(),
            actor: "Author".into(),
            target: String::new(),
            excerpt: String::new(),
            emails: vec![],
        };
        let payload = d.payload("https://example.org", "slack");
        let text = "Author: &lt;!channel&gt; &amp; &lt;@U123&gt; (mention)";
        assert_eq!(payload["text"], text);
        assert_eq!(payload["blocks"][0]["text"]["text"], text);
    }
    #[test]
    fn rfc4231() {
        assert_eq!(
            hmac(&[0x0b; 20], b"Hi There"),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hmac(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            ),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }
}
