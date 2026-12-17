# Documentation

Paraph is a Markdown editor for teams that runs on your own server. Try it in the [live demo](https://demo.paraph.page), or set it up now.

## Start with an agent

Paste this into Claude Code, Codex or another coding agent:

```text
Set up Paraph on my server. Follow https://paraph.page/setup.md
```

To do it by hand, follow [Docker Compose](self-hosting.md#docker-compose) or [a single binary with systemd](self-hosting.md#single-binary-with-systemd).

## Guides

- [Self-hosting](self-hosting.md): install, reverse proxy, configuration, backups and upgrades
- [Authentication](authentication.md): single sign-on, the local administrator and share links
- [MCP and AI agents](mcp-agents.md): connect an agent, choose what it may do, and the full tool list
- [Git sync](git-sync.md): keep documents and a Git repository in step (experimental)
- [Architecture](architecture.md): how the server, the editor and storage fit together

Something missing or wrong? [Open an issue](https://github.com/mr-karan/paraph/issues).
