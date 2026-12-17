# Set up Paraph

Instructions for an AI agent that installs Paraph for its user. Paraph is a self-hosted collaborative Markdown editor. These steps run it with Docker Compose and SQLite, behind HTTPS.

If you are a person, paste this into your agent: `Set up Paraph on my server. Follow https://paraph.page/setup.md`. To do it by hand, read the [self-hosting guide](https://github.com/mr-karan/paraph/blob/main/docs/self-hosting.md).

## Rules

- Ask before you install software, change DNS or a firewall, or edit a reverse proxy that already runs.
- Never print the admin password in the chat. It stays in `.env`.
- If `~/paraph` or a Paraph container already exists, do not overwrite it. Ask the user, or go to [Upgrade](#upgrade).
- If a step fails, show the error and stop. Do not turn off a security setting to get past it.

## 1. Ask the user

Ask for these together, and skip what you already know:

1. Which server? This machine, or a host you reach over SSH. Run every command below on that server.
2. Which domain, such as `docs.example.com`? Its DNS record must point to the server. Without a domain, set up a local trial: use `http://localhost:8080` as the URL and skip steps 4 and 5.
3. Which email for the first administrator?

Use SQLite. Choose PostgreSQL only if the user asks, and then follow the [full guide](https://raw.githubusercontent.com/mr-karan/paraph/main/docs/self-hosting.md).

## 2. Check the server

```sh
docker compose version                        # needs Compose v2
docker ps --format '{{.Names}} {{.Ports}}'    # what already runs
curl -s -o /dev/null http://127.0.0.1:8080 && echo "port 8080 is taken"
```

If port 8080 is taken, pick a free port. In step 3, change `127.0.0.1:8080:8080` in `docker-compose.yml` to `127.0.0.1:YOUR_PORT:8080` before you start Paraph. Use your port in every later command.

## 3. Start Paraph

Set the URL and the email from step 1. The password line generates a password.

```sh
mkdir ~/paraph && cd ~/paraph
curl -fsSL https://raw.githubusercontent.com/mr-karan/paraph/main/deploy/docker-compose.sqlite.yml -o docker-compose.yml
(umask 077; cat > .env) <<EOF
PARAPH__APP__PUBLIC_URL=https://docs.example.com
PARAPH__AUTH__LOCAL_ADMIN_EMAIL=admin@example.com
PARAPH__AUTH__LOCAL_ADMIN_PASSWORD=$(head -c 24 /dev/urandom | base64)
EOF
docker compose up -d --wait
curl -fsS http://127.0.0.1:8080/api/v1/health
```

The last command prints `"status":"ok"`. If it does not, read `docker compose logs paraph`.

## 4. Add HTTPS

Paraph listens on `127.0.0.1` only. A reverse proxy on the same server makes it public.

**If a proxy already runs, use it.** Add a site for the domain and leave the other sites alone. The proxy must:

- pass WebSocket upgrades
- send responses without buffering
- allow 25 MB uploads
- return 404 for `/metrics`

The [full guide](https://raw.githubusercontent.com/mr-karan/paraph/main/docs/self-hosting.md) has an Nginx example.

**If not, install [Caddy](https://caddyserver.com/docs/install).** It gets the certificate by itself and needs ports 80 and 443 open. Add this to `/etc/caddy/Caddyfile`, then run `sudo systemctl reload caddy`:

```caddy
docs.example.com {
	respond /metrics 404

	request_body {
		max_size 25MB
	}

	reverse_proxy 127.0.0.1:8080
}
```

Then tell Paraph to trust the proxy. Without this, all visitors share one sign-in limit.

```sh
cd ~/paraph
gateway=$(docker network inspect paraph_default -f '{{(index .IPAM.Config 0).Gateway}}')
echo "PARAPH__SERVER__TRUSTED_PROXIES=$gateway/32" >> .env
docker compose up -d --wait
```

This address is right for a proxy that runs directly on the server. If the proxy runs in a container, see "Trusted proxies" in the full guide.

## 5. Check the public address

```sh
curl -fsS https://docs.example.com/api/v1/health
curl -s -o /dev/null -w '%{http_code}\n' https://docs.example.com/metrics    # 404
```

## 6. Tell the user

- The URL and the email to sign in with.
- How to read the password. They run this themselves on the server: `grep PASSWORD ~/paraph/.env`
- Documents and images are in the Docker volume `paraph_paraph-data`. `docker compose down -v` deletes them.
- How to back up and upgrade, from the sections below.

Then offer these, and wait for an answer:

- [Single sign-on](https://raw.githubusercontent.com/mr-karan/paraph/main/docs/authentication.md) with their identity provider.
- A daily backup, copied to another machine.
- [A connection for you over MCP](https://raw.githubusercontent.com/mr-karan/paraph/main/docs/mcp-agents.md), so you can suggest edits that they accept or reject.

## Back up

```sh
cd ~/paraph
name=paraph-$(date +%Y%m%d-%H%M%S).tar.zst
docker compose exec -T paraph paraph backup --out "/data/$name" &&
docker compose cp "paraph:/data/$name" "./$name" &&
docker compose exec -T paraph rm "/data/$name"
```

## Upgrade

Read the [release notes](https://github.com/mr-karan/paraph/releases) and back up first. An older version may not open the database after an upgrade.

```sh
cd ~/paraph
docker compose pull && docker compose up -d --wait
curl -fsS http://127.0.0.1:8080/api/v1/health
```
