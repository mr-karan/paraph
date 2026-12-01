use openidconnect::reqwest::{redirect::Policy, Client, Url};
use serde_json::{json, Value};
use std::error::Error;
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(windows)]
use std::os::windows::io::AsHandle;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub async fn bridge(url: Option<String>, token: Option<String>) -> Result<(), Box<dyn Error>> {
    let url = url
        .or_else(|| std::env::var("PARAPH_URL").ok())
        .ok_or("set --url or PARAPH_URL")?;
    let token = token
        .or_else(|| std::env::var("PARAPH_TOKEN").ok())
        .ok_or("set --token or PARAPH_TOKEN")?;
    let mut endpoint = Url::parse(&url).map_err(|_| "invalid MCP URL")?;
    let path = endpoint.path().trim_end_matches('/');
    let path = if path.ends_with("/mcp") {
        path.to_owned()
    } else {
        format!("{path}/mcp")
    };
    endpoint.set_path(&path);
    let client = Client::builder()
        .timeout(Duration::from_secs(60))
        .redirect(Policy::none())
        .build()?;
    // The pinned Tokio build exposes async files without its io-std feature.
    #[cfg(unix)]
    let (input, output) = (
        std::io::stdin().as_fd().try_clone_to_owned()?,
        std::io::stdout().as_fd().try_clone_to_owned()?,
    );
    #[cfg(windows)]
    let (input, output) = (
        std::io::stdin().as_handle().try_clone_to_owned()?,
        std::io::stdout().as_handle().try_clone_to_owned()?,
    );
    let mut lines = BufReader::new(tokio::fs::File::from_std(input.into())).lines();
    let mut stdout = tokio::fs::File::from_std(output.into());
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = serde_json::from_str(&line)?;
        let reply = match forward(&client, &endpoint, &token, line).await {
            Ok(Some(response)) => response,
            Ok(None) => continue,
            Err(error) => match message.get("id") {
                Some(id) => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":error}})
                }
                None => {
                    eprintln!("paraph mcp: {error}");
                    continue;
                }
            },
        };
        let mut bytes = serde_json::to_vec(&reply)?;
        bytes.push(b'\n');
        let write = async {
            stdout.write_all(&bytes).await?;
            stdout.flush().await
        }
        .await;
        if let Err(error) = write {
            if error.kind() == std::io::ErrorKind::BrokenPipe {
                return Ok(());
            }
            return Err(error.into());
        }
    }
    Ok(())
}

async fn forward(
    client: &Client,
    endpoint: &Url,
    token: &str,
    line: String,
) -> Result<Option<Value>, String> {
    let response = client
        .post(endpoint.clone())
        .bearer_auth(token)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(line)
        .send()
        .await
        .map_err(transport_error)?;
    if !response.status().is_success() {
        return Err(format!(
            "MCP endpoint returned HTTP {}",
            response.status().as_u16()
        ));
    }
    let bytes = response.bytes().await.map_err(transport_error)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| "invalid JSON from MCP endpoint".into())
}

fn transport_error(error: openidconnect::reqwest::Error) -> String {
    if error.is_timeout() {
        "MCP request timed out"
    } else {
        "MCP transport failed"
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stalled_endpoint_returns_a_sanitized_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint =
            Url::parse(&format!("http://{}/mcp", listener.local_addr().unwrap())).unwrap();
        let client = Client::builder()
            .timeout(Duration::from_millis(50))
            .build()
            .unwrap();
        let result = forward(&client, &endpoint, "opaque-test-token", String::from("{}")).await;
        assert_eq!(result, Err("MCP request timed out".into()));
    }
}
