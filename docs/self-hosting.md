# Self-hosting

Paraph ships as one binary with the web app embedded, and as a multi-arch container image at `ghcr.io/mr-karan/paraph`. It stores data in SQLite or PostgreSQL plus an attachment directory.

- [Requirements](#requirements)
- [Docker Compose](#docker-compose)
- [Single binary with systemd](#single-binary-with-systemd)
- [Reverse proxy](#reverse-proxy)
- [Configuration](#configuration)
- [Prometheus metrics](#prometheus-metrics)
- [Health checks](#health-checks)
- [Backup, restore, and export](#backup-restore-and-export)
- [Upgrades](#upgrades)

## Requirements

- Linux (`x86_64` or `aarch64`) or macOS (`aarch64`) for release binaries. The container image covers `linux/amd64` and `linux/arm64`.
- A public HTTPS URL. Paraph uses it for OIDC callbacks, share links, cookie security, and the MCP endpoint.
- An authentication method: OIDC, a local administrator, or both. See [authentication.md](authentication.md).
- PostgreSQL 15 or newer if you choose PostgreSQL.

## Docker Compose

The repository ships two Compose templates in [`deploy/`](../deploy). Both read settings from `deploy/.env` and bind Paraph to `127.0.0.1:8080` on the host, so a reverse proxy terminates TLS.

Create `deploy/.env` with mode `0600`:

```dotenv
PARAPH__APP__PUBLIC_URL=https://docs.example.com
PARAPH__AUTH__LOCAL_ADMIN_EMAIL=admin@example.com
PARAPH__AUTH__LOCAL_ADMIN_PASSWORD='replace-with-a-generated-password'
# Pin a release instead of latest:
# PARAPH_IMAGE=ghcr.io/mr-karan/paraph:v0.1.0
```

### SQLite

One container. The `paraph-data` volume holds the database and attachments.

```sh
docker compose --env-file deploy/.env -f deploy/docker-compose.sqlite.yml up -d
```

### PostgreSQL

Add `POSTGRES_PASSWORD` to `deploy/.env`. The template puts it in a connection URL, so use a URL-safe value such as the output of `openssl rand -hex 32`.

```sh
docker compose --env-file deploy/.env -f deploy/docker-compose.postgres.yml up -d
```

PostgreSQL data and Paraph attachments use separate volumes (`paraph-pgdata`, `paraph-attachments`).

### Image details

- Runs as UID/GID `10001` with `/data` as the only volume.
- Defaults: `PARAPH__SERVER__LISTEN=0.0.0.0:8080`, `PARAPH__DB__URL=sqlite:///data/paraph.db?mode=rwc`, `PARAPH__STORAGE__DATA_DIR=/data/attachments`.
- Has a `HEALTHCHECK` on `/api/v1/health`.
- Includes `git`, so `paraph git-sync` runs inside the container against a mounted work tree. See [git-sync.md](git-sync.md).
- To build locally: `docker build -t paraph:local .` then set `PARAPH_IMAGE=paraph:local`.

## Single binary with systemd

1. Download the tarball for your platform from [GitHub Releases](https://github.com/mr-karan/paraph/releases) and check it:

   ```sh
   sha256sum --check --ignore-missing SHA256SUMS
   tar -xzf paraph-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
   sudo install -m 0755 paraph /usr/local/bin/paraph
   ```

2. Create the service account:

   ```sh
   sudo useradd --system --home-dir /var/lib/paraph --shell /usr/sbin/nologin paraph
   ```

3. Install the configuration:

   ```sh
   sudo install -d -m 0750 -o root -g paraph /etc/paraph
   sudo install -m 0640 -o root -g paraph config.sample.toml /etc/paraph/config.toml
   ```

   In `/etc/paraph/config.toml`, set at least:

   ```toml
   [app]
   public_url = "https://docs.example.com"

   [server]
   listen = "127.0.0.1:8080"
   trusted_proxies = ["127.0.0.1/32"]

   [db]
   url = "sqlite:///var/lib/paraph/paraph.db?mode=rwc"
   # or: url = "postgres://paraph:PASSWORD@db.internal/paraph"

   [storage]
   data_dir = "/var/lib/paraph/attachments"
   ```

   Then configure OIDC or the local administrator.

4. Install and start the unit. [`deploy/paraph.service`](../deploy/paraph.service) uses `StateDirectory=paraph` and a hardened sandbox.

   ```sh
   sudo install -m 0644 deploy/paraph.service /etc/systemd/system/paraph.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now paraph.service
   journalctl -u paraph -f
   ```

`paraph serve` logs JSON to stdout. Set `RUST_LOG` (for example `RUST_LOG=info,paraph_server=debug`) to change verbosity.

## Reverse proxy

The proxy must pass WebSocket upgrades (`/api/v1/docs/{id}/ws`), keep Server-Sent Events unbuffered (`/api/v1/notifications/stream`), and allow request bodies a little above `storage.max_attachment_bytes` (20 MiB by default).

### Caddy

[`deploy/Caddyfile`](../deploy/Caddyfile) handles TLS, WebSockets, and SSE, and hides `/metrics` from the public:

```caddy
docs.example.com {
	respond /metrics 404

	request_body {
		max_size 25MB
	}

	reverse_proxy 127.0.0.1:8080
}
```

### Nginx

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}

server {
    listen 443 ssl;
    http2 on;
    server_name docs.example.com;
    # ssl_certificate and ssl_certificate_key go here.

    client_max_body_size 25m;

    location = /metrics { return 404; }

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_buffering off;
        proxy_read_timeout 1h;
    }
}
```

### Trusted proxies

Paraph ignores `X-Forwarded-For` and `X-Real-Ip` unless the connection comes from an address in `server.trusted_proxies`. Set it to the address Paraph sees for the proxy:

| Setup | Value |
| :--- | :--- |
| Proxy on the same host as the binary | `["127.0.0.1/32"]` |
| Proxy on the Docker host, Paraph in Compose | The Compose bridge gateway, for example `["172.18.0.1/32"]` |
| Proxy in the same Compose network | The proxy's container IP or a dedicated proxy network CIDR |

In the environment, use a comma-separated list: `PARAPH__SERVER__TRUSTED_PROXIES=127.0.0.1/32`. Trust only addresses your proxies control. Without this setting, every client behind the proxy shares the proxy's IP in login rate limits and audit logs.

## Configuration

`paraph serve --config /path/to/config.toml` loads TOML settings. Environment variables override them: `PARAPH__` followed by the section and key in upper case, joined with `__`. For example, `PARAPH__APP__PUBLIC_URL` overrides `app.public_url`. List values take comma-separated entries.

[`config.sample.toml`](../config.sample.toml) documents every key. The ones most deployments touch:

| Key | Default | Notes |
| :--- | :--- | :--- |
| `app.public_url` | `http://127.0.0.1:8080` | Use `https://` in production. Enables `__Host-` `Secure` cookies. |
| `server.listen` | `127.0.0.1:8080` | The container image sets `0.0.0.0:8080`. |
| `server.trusted_proxies` | `[]` | See [Trusted proxies](#trusted-proxies). |
| `db.url` | `sqlite://paraph.db` | `sqlite://...` or `postgres://...`. Add `?mode=rwc` to let SQLite create the file. |
| `storage.data_dir` | `paraph-data` beside the database | Set a durable absolute path for PostgreSQL. |
| `storage.max_attachment_bytes` | `20971520` | Per upload. |
| `auth.session_ttl_days` | `14` | Sliding session lifetime, 1 to 365. |
| `metrics.enabled` | `false` | See [Prometheus metrics](#prometheus-metrics). |
| `webhooks.allow_private_ips` | `false` | Allow webhook delivery to private networks and localhost. |
| `smtp.*` | disabled | Email notifications. `tls_mode` is `starttls`, `smtps`, or `none`. |

## Prometheus metrics

`/metrics` is compiled in and off by default. Enable it with `metrics.enabled = true` or `PARAPH__METRICS__ENABLED=true`. To require authentication, set `PARAPH__METRICS__BEARER_TOKEN` and configure Prometheus to send it:

```yaml
scrape_configs:
  - job_name: paraph
    authorization:
      credentials_file: /etc/prometheus/paraph-token
    static_configs:
      - targets: ["127.0.0.1:8080"]
```

Exposed series include `paraph_build_info`, `paraph_http_requests_total`, `paraph_mcp_requests_total`, `paraph_mcp_tool_calls_total`, `paraph_wal_flushes_total`, `paraph_wal_flush_errors_total`, `paraph_wal_flush_duration_seconds`, `paraph_compactions_total`, and `paraph_webhook_deliveries_total`.

Scrape the main listener from inside your network (`http://paraph:8080/metrics` in Compose). Block `/metrics` at the public proxy as the examples above do.

## Health checks

| Endpoint | Response |
| :--- | :--- |
| `GET /healthz` | `ok` while the process is up. |
| `GET /api/v1/health` | `{"data":{"status":"ok","version":"0.1.0","db":"sqlite"}}`, or `503 DB_UNAVAILABLE` when the database is unreachable. |

## Backup, restore, and export

Run these with the same configuration and environment as the service, as a user that can read the database and attachments. Each command refuses to overwrite an existing output path.

```sh
# Database rows and attachments in one portable archive.
paraph backup --config /etc/paraph/config.toml --out /backups/paraph-2026-12-01.tar.zst

# Markdown, CriticMarkup, and Loro snapshots for every active document.
paraph export-all --config /etc/paraph/config.toml --out /backups/paraph-documents.tar.zst
```

In the container, run them with `docker compose exec`:

```sh
docker compose -f deploy/docker-compose.sqlite.yml exec paraph \
  paraph backup --out /data/paraph-backup.tar.zst
```

Backups are portable between SQLite and PostgreSQL. To restore, point a configuration at an empty database and an empty attachment directory, keep the target service stopped, and run:

```sh
paraph restore --config /path/to/empty-target.toml \
  --in paraph-backup.tar.zst --confirm-empty-target
```

`--max-expanded-bytes` caps the uncompressed size staged during restore (2 GiB by default).

Single documents export from the editor or from `GET /api/v1/docs/{id}/export?format=md|critic|zip`.

## Upgrades

Migrations run automatically at startup. Take a `paraph backup` before upgrading, then replace the binary or pull the new image and restart. Release notes call out any change that needs manual steps.
