use crate::config::{SmtpConfig, TlsMode};
use argon2::password_hash::Encoding;
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
};

trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}
type Connection = BufReader<Box<dyn Transport>>;
fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
async fn reply(conn: &mut Connection, expected: u16) -> io::Result<Vec<String>> {
    let mut lines = Vec::new();
    while lines.len() < 64 {
        let mut line = Vec::new();
        loop {
            let buf = conn.fill_buf().await?;
            if buf.is_empty() {
                return Err(invalid("SMTP connection closed"));
            }
            let n = buf
                .iter()
                .position(|b| *b == b'\n')
                .map_or(buf.len(), |i| i + 1);
            if n + line.len() > 512 {
                return Err(invalid("SMTP response line too long"));
            }
            line.extend_from_slice(&buf[..n]);
            conn.consume(n);
            if line.ends_with(b"\n") {
                break;
            }
        }
        let raw = std::str::from_utf8(&line).map_err(|_| invalid("invalid SMTP response"))?;
        if !raw.ends_with("\r\n")
            || raw.get(..3).and_then(|s| s.parse::<u16>().ok()) != Some(expected)
        {
            return Err(invalid("unexpected SMTP response code"));
        }
        let last = match line.get(3) {
            Some(b' ') | Some(b'\r') => true,
            Some(b'-') => false,
            _ => return Err(invalid("invalid SMTP response")),
        };
        lines.push(raw.get(4..).unwrap_or("").trim().to_ascii_uppercase());
        if last {
            return Ok(lines);
        }
    }
    Err(invalid("too many SMTP response lines"))
}
async fn command(conn: &mut Connection, cmd: &str, code: u16) -> io::Result<Vec<String>> {
    conn.write_all(cmd.as_bytes()).await?;
    conn.write_all(b"\r\n").await?;
    conn.flush().await?;
    reply(conn, code).await
}
async fn secure(stream: Box<dyn Transport>, host: &str) -> io::Result<Connection> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|_| invalid("invalid SMTP host"))?;
    Ok(BufReader::new(Box::new(
        tokio_rustls::TlsConnector::from(Arc::new(tls))
            .connect(name, stream)
            .await?,
    )))
}
pub(super) async fn send(c: &SmtpConfig, to: &str, body: &str) -> io::Result<()> {
    for addr in [&*c.from, to] {
        if !addr.is_ascii()
            || addr.bytes().any(|b| b <= 32 || b == 127)
            || addr.contains(['<', '>'])
            || !addr.contains('@')
        {
            return Err(invalid("invalid SMTP address"));
        }
    }
    tokio::time::timeout(Duration::from_secs(10), transaction(c, to, body))
        .await
        .map_err(|_| invalid("SMTP timed out"))?
}
async fn transaction(c: &SmtpConfig, to: &str, body: &str) -> io::Result<()> {
    let tcp: Box<dyn Transport> = Box::new(TcpStream::connect((&*c.host, c.port)).await?);
    let mut conn: Connection = match c.tls_mode {
        TlsMode::Smtps => secure(tcp, &c.host).await?,
        _ => BufReader::new(tcp),
    };
    reply(&mut conn, 220).await?;
    let mut capabilities = command(&mut conn, "EHLO localhost", 250).await?;
    if matches!(c.tls_mode, TlsMode::Starttls) {
        if !capabilities.iter().any(|s| s == "STARTTLS") {
            return Err(invalid("SMTP server requires STARTTLS support"));
        }
        command(&mut conn, "STARTTLS", 220).await?;
        conn = secure(conn.into_inner(), &c.host).await?;
        capabilities = command(&mut conn, "EHLO localhost", 250).await?;
    }
    if !c.username.is_empty() {
        if !capabilities
            .iter()
            .filter_map(|s| s.strip_prefix("AUTH "))
            .any(|s| s.split_whitespace().any(|v| v == "PLAIN"))
        {
            return Err(invalid("SMTP server lacks AUTH PLAIN"));
        }
        let input = format!("\0{}\0{}", c.username, c.password);
        let mut buf = vec![0; input.len().div_ceil(3) * 4];
        let encoded = Encoding::B64
            .encode(input.as_bytes(), &mut buf)
            .map_err(|_| invalid("invalid SMTP credentials"))?;
        let padding = "=".repeat((4 - encoded.len() % 4) % 4);
        command(&mut conn, &format!("AUTH PLAIN {encoded}{padding}"), 235).await?;
    }
    command(&mut conn, &format!("MAIL FROM:<{}>", c.from), 250).await?;
    command(&mut conn, &format!("RCPT TO:<{to}>"), 250).await?;
    command(&mut conn, "DATA", 354).await?;
    let mut encoded = vec![0; body.len().div_ceil(3) * 4];
    let encoded = Encoding::B64
        .encode(body.as_bytes(), &mut encoded)
        .map_err(|_| invalid("invalid mail body"))?;
    let encoded = format!("{encoded}{}", "=".repeat((4 - encoded.len() % 4) % 4));
    let mut message=format!("From: {}\r\nTo: {to}\r\nSubject: Paraph notification\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n",c.from);
    for chunk in encoded.as_bytes().chunks(76) {
        message.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        message.push_str("\r\n");
    }
    message.push('.');
    command(&mut conn, &message, 250).await?;
    command(&mut conn, "QUIT", 221).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn smtp_with_and_without_auth() {
        for auth in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = SmtpConfig {
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().port(),
                from: "server@example.org".into(),
                tls_mode: TlsMode::None,
                username: if auth { "user" } else { "" }.into(),
                password: "secret".into(),
                ..Default::default()
            };
            let server = tokio::spawn(async move {
                let mut conn = BufReader::new(listener.accept().await.unwrap().0);
                conn.write_all(b"220 test\r\n").await.unwrap();
                let mut expected = vec![("EHLO localhost", "250-example\r\n250 AUTH PLAIN")];
                if auth {
                    expected.push(("AUTH PLAIN AHVzZXIAc2VjcmV0", "235 OK"))
                }
                expected.extend([
                    ("MAIL FROM:<server@example.org>", "250 OK"),
                    ("RCPT TO:<user@example.org>", "250 OK"),
                    ("DATA", "354 message"),
                ]);
                for (cmd, response) in expected {
                    let mut line = String::new();
                    conn.read_line(&mut line).await.unwrap();
                    assert_eq!(line.trim_end(), cmd);
                    conn.write_all(format!("{response}\r\n").as_bytes())
                        .await
                        .unwrap();
                }
                let mut msg = String::new();
                loop {
                    let mut line = String::new();
                    assert!(conn.read_line(&mut line).await.unwrap() > 0);
                    if line == ".\r\n" {
                        break;
                    }
                    msg.push_str(&line);
                }
                assert!(msg.ends_with("\r\n\r\neA==\r\n"));
                conn.write_all(b"250 OK\r\n").await.unwrap();
                let mut quit = String::new();
                conn.read_line(&mut quit).await.unwrap();
                assert_eq!(quit, "QUIT\r\n");
                conn.write_all(b"221 Bye\r\n").await.unwrap();
            });
            assert!(
                send(&config, "x@example.org\r\nBcc: other@example.org", "x")
                    .await
                    .is_err()
            );
            send(&config, "user@example.org", "x").await.unwrap();
            server.await.unwrap();
        }
    }
}
