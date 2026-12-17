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
