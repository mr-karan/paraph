# Public demo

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

The following defaults are for an hourly reset and 1,000 concurrent visitors.
Each open editor tab uses a socket until it disconnects. When either socket
limit is reached the editor asks the visitor to try again in a few minutes.

| Setting under `[demo]` | Default | Scope |
| --- | ---: | --- |
| `max_sockets` | 1,250 | Concurrent document sockets |
| `max_sockets_per_guest` | 4 | Concurrent document sockets per guest |
| `max_signins` | 6,000 | Successful sign-ins per reset |
| `max_signins_per_network` | 128 | Sign-ins per reset per IPv4 address or IPv6 /56 |

A rolling minute admits one quarter of `max_signins` (at least 60), subject
to the reset limits. Successful writes count until reset. Shared budgets
scale with `max_signins`, rounding fractions up.

| Operation | Per guest | Per document | Across guests | Share of `max_signins` |
| --- | ---: | ---: | ---: | ---: |
| Create documents | 8 | | 2,000 | 1/3 |
| Import Markdown | 5 | | 1,500 | 1/4 |
| Save or restore versions, or submit approvals (combined) | 8 | 64 | 3,000 | 1/2 |
| Create folders | 16 | | 3,000 | 1/2 |
| Create comments, reply, or edit messages (combined) | 32 | 256 | 12,000 | 2 |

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
