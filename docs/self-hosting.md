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

Clone the repository and create `deploy/.env`, readable only by you. Use your own domain and email. The command generates the admin password.

```sh
git clone https://github.com/mr-karan/paraph && cd paraph
(umask 077; cat > deploy/.env) <<EOF
PARAPH__APP__PUBLIC_URL=https://docs.example.com
PARAPH__AUTH__LOCAL_ADMIN_EMAIL=admin@example.com
PARAPH__AUTH__LOCAL_ADMIN_PASSWORD=$(head -c 24 /dev/urandom | base64)
EOF
```

To pin a release instead of `latest`, add `PARAPH_IMAGE=ghcr.io/mr-karan/paraph:v0.3.0`.

### SQLite

One container. The `paraph-data` volume holds the database and attachments.

```sh
docker compose --env-file deploy/.env -f deploy/docker-compose.sqlite.yml up -d
```

### PostgreSQL

Add `POSTGRES_PASSWORD` to `deploy/.env`. The template puts it in a connection URL, so use a URL-safe value such as 64 hex characters:

```sh
echo "POSTGRES_PASSWORD=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')" >> deploy/.env
```

Then start both containers:

```sh
docker compose --env-file deploy/.env -f deploy/docker-compose.postgres.yml up -d
```

PostgreSQL data and Paraph attachments use separate volumes (`paraph-pgdata`, `paraph-attachments`).

### First sign-in

Check that Paraph is up, then open your public URL and sign in with the email and password from `deploy/.env`:

```sh
curl http://127.0.0.1:8080/api/v1/health
```

### Image details

- Runs as UID/GID `10001` with `/data` as the only volume.
- Defaults: `PARAPH__SERVER__LISTEN=0.0.0.0:8080`, `PARAPH__DB__URL=sqlite:///data/paraph.db?mode=rwc`, `PARAPH__STORAGE__DATA_DIR=/data/attachments`.
- Has a `HEALTHCHECK` on `/api/v1/health`.
- Includes `git`, so `paraph git-sync` runs inside the container against a mounted work tree. See [git-sync.md](git-sync.md).
- To build locally: `docker build -t paraph:local .` then set `PARAPH_IMAGE=paraph:local`.

## Single binary with systemd

These steps are for Linux with glibc 2.34 or newer. For arm64, use `aarch64-unknown-linux-gnu` in the archive name.

1. Download the release, check it and install the binary. The config and systemd unit come from the same tag.

   ```sh
   V=v0.3.0
   A=paraph-$V-x86_64-unknown-linux-gnu.tar.gz
   R=https://github.com/mr-karan/paraph/releases/download/$V
   S=https://raw.githubusercontent.com/mr-karan/paraph/$V
   curl -fLO "$R/$A" && curl -fLO "$R/SHA256SUMS" &&
   curl -fLO "$S/config.sample.toml" && curl -fLO "$S/deploy/paraph.service" &&
   sha256sum --check --ignore-missing SHA256SUMS &&
   tar -xzf "$A" &&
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
   sudo install -m 0644 paraph.service /etc/systemd/system/paraph.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now paraph.service
   journalctl -u paraph -f
   ```

`paraph serve` logs JSON to stdout. Set `RUST_LOG` (for example `RUST_LOG=info,paraph_server=debug`) to change verbosity.

## Reverse proxy

The proxy must pass WebSocket upgrades (`/api/v1/docs/{id}/ws`), keep Server-Sent Events unbuffered (`/api/v1/notifications/stream`), and allow request bodies a little above `storage.max_attachment_bytes` (20 MiB by default).

### Caddy

[`deploy/Caddyfile`](../deploy/Caddyfile) handles TLS, WebSockets, and SSE, and hides `/metrics` from the public. Change the domain to yours:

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
| `db.url` | `sqlite://paraph.db` | `sqlite://...` or `postgres://...`. A relative SQLite path starts from the working directory of the process, so use an absolute one. |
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
| `GET /api/v1/health` | `{"data":{"status":"ok","version":"0.3.0","db":"sqlite"}}`, or `503 DB_UNAVAILABLE` when the database is unreachable. |

## Backup, restore, and export

A backup holds the database and the attachments. Copying only the database leaves the images behind.

Run these commands with the same configuration and environment as the service, as the same user. Each one stops if the source database does not exist or the output file already does, and prints the number of documents it saved.

```sh
# Database rows and attachments in one portable archive.
paraph backup --config /etc/paraph/config.toml --out /backups/paraph-2026-12-01.tar.zst

# Markdown, CriticMarkup, and Loro snapshots for every active document.
paraph export-all --config /etc/paraph/config.toml --out /backups/paraph-documents.tar.zst
```

Single documents export from the editor or from `GET /api/v1/docs/{id}/export?format=md|critic|zip`.

### Back up from Compose

Write the archive inside the container, then move it off the data volume:

```sh
compose() { docker compose --env-file deploy/.env -f deploy/docker-compose.sqlite.yml "$@"; }
name=paraph-$(date +%Y%m%d-%H%M%S).tar.zst
compose exec paraph paraph backup --out "/data/$name" &&
compose cp "paraph:/data/$name" "./$name" &&
compose exec paraph rm "/data/$name"
```

Keep a copy on another machine.

### Restore

Restore needs an empty database and an empty attachment directory. Backups move between SQLite and PostgreSQL in both directions.

```sh
paraph restore --config /path/to/empty-target.toml \
  --in paraph-backup.tar.zst --confirm-empty-target
```

In Compose, use a new project so the running one stays untouched, and leave its `paraph` service stopped:

```sh
compose() { docker compose -p paraph-restore --env-file deploy/.env -f deploy/docker-compose.sqlite.yml "$@"; }
compose run -T --rm --no-deps --entrypoint sh paraph -ec \
  'umask 077; cat > /tmp/in.tar.zst; paraph restore --in /tmp/in.tar.zst --confirm-empty-target' < paraph-backup.tar.zst
```

For PostgreSQL, start the new database first with `compose up -d --wait postgres`.

Restore stages the archive uncompressed and stops at 2 GiB. Raise `--max-expanded-bytes` for a larger one, and leave that much free disk.

A restore also brings back the access that existed when the backup was taken. Sessions signed out since then work again, and so do revoked tokens and share links, old roles and old webhooks. Before you let anyone in, revoke sessions and review tokens and webhooks in `/admin`, and check the share links on sensitive documents.

Try a restore before you need one: restore to a new target, open a document and check that its images load.

## Upgrades

Take a backup first. Migrations run when the new version starts, and an older version may not open the database afterwards. Release notes call out any change that needs manual steps.

With Compose, set the new tag in `PARAPH_IMAGE` if you pin one, then pull and recreate the container. `restart` keeps the old image.

```sh
compose() { docker compose --env-file deploy/.env -f deploy/docker-compose.sqlite.yml "$@"; }
compose pull paraph && compose up -d --wait paraph
curl http://127.0.0.1:8080/api/v1/health
```

With systemd, repeat step 1 of the [binary install](#single-binary-with-systemd) and run `sudo systemctl restart paraph`.

The health response shows the running version. To go back to the older version, restore the backup into a new target with that version.

## Public demo

Give the demo its own database and storage directory. Each time the server starts with
`PARAPH__DEMO__ENABLED=true`, it seeds Fernway in an empty database or resets
a database previously marked by the demo seeder. Startup refuses other populated databases.
A second space, Paraph docs, holds these guides. Guests can comment and suggest changes there.
Visitors choose **Enter demo** to join as editors. Anyone can read and change the shared
documents. Uploads, external delivery, sharing links, tokens and management
actions are disabled.

The server exits gracefully after `PARAPH__DEMO__RESET_INTERVAL` seconds (default
3600). Configure systemd with `Restart=always` or Podman with `--restart=always`.
Set the public URL and trusted proxies as for a regular HTTPS deployment so guest
rate limits use the visitor's IP.

The following quotas count successful operations during one reset interval. Each IPv4
address or IPv6 /56 can sign in four guests, with up to 512 guest sign-ins overall.

| Operation | Per guest | Per document | Across guests |
| --- | ---: | ---: | ---: |
| Create documents | 8 | | 64 |
| Import Markdown | 5 | | 64 |
| Save or restore versions, or submit approvals (combined) | 8 | 16 | 128 |
| Create folders | 16 | | 128 |
| Create comments, reply, or edit messages (combined) | 32 | 64 | 512 |

Compaction saves at most one automatic version per document every ten minutes.
Repeated approvals at the same frontier reuse the reviewer's latest approval version.
Unchanged manual saves return HTTP 409. The demo document size limit defaults to
1 MiB. Set `[demo].max_doc_bytes` to change it. The lower of this value and
`[server].max_doc_bytes` applies to creation, imports and live edits.

Set `[demo].max_database_bytes` (default 256 MiB) to pause guest writes until reset
when SQLite allocated pages or the PostgreSQL database reach that size. The server
samples up to once every two seconds, so writes in flight can exceed the threshold.

Use a separate size-capped volume for the demo database and leave space for
transaction logs and SQLite compaction. The startup reset clears and reseeds
in one transaction. PostgreSQL truncates the demo tables and SQLite runs VACUUM afterward. A full volume can prevent
startup. Free space or expand the demo volume before restarting.

For a one-time seed, stop the server and run `paraph seed-demo --config config.toml`.
Add `--reset` to replace a previously marked demo workspace.
