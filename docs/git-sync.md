# Git sync

> **Experimental.** `paraph git-sync` is new in v0.1.0. Commit or back up the work tree before every sync, and report problems on [GitHub](https://github.com/mr-karan/paraph/issues).

`paraph git-sync` keeps a set of Paraph documents and a directory of Markdown files in a Git work tree in step, in both directions. Edit in Paraph with live collaboration and review, or edit the files in your usual tools and pull requests, and the next sync carries the changes across.

## How it works

One run syncs one **scope** with one work tree:

- `--team <slug>`: all documents of that team. This is the usual choice.
- No `--team`: the built-in workspace owner's personal documents.

Each document maps to `<folder>/<subfolder>/<slug>.md`, following its Paraph folder path. Each file starts with frontmatter that Paraph writes deterministically:

```markdown
---
paraph_id: 0193c3f2-6c1e-7a4b-9f3d-2b8c4e1a7d55
slug: caching-rfc
title: "Caching RFC"
tags: ["rfc","backend"]
folder: "Engineering/RFCs"
---

# Caching RFC
...
```

The work tree root also gets `.paraph-sync.json`, a manifest that records for every tracked document its path and the file hash both sides agreed on at the last sync. Commit it with the documents. It lets each run tell which side changed.

A run has two phases:

1. **Pull (Git to Paraph).** For each `.md` file:
   - A tracked file whose content changed since the last sync, while the document did not, is applied to the document as a direct edit. Unchanged blocks keep their comments and open suggestions.
   - A new file without a known `paraph_id` creates a document, plus folders for its directory path.
   - When both the file and the document changed since the last sync, Paraph keeps its own text as the accepted version and applies the Git version of the **body** as a **suggestion** attributed to the sync author, so a reviewer accepts or rejects it in the editor. The push phase then writes the accepted version back to the file. The report lists the file under `conflicts`. Retrying the same Git revision reuses the same suggestion instead of creating a second one.

     A suggestion carries body edits only. Conflicting `title` or `tags` edits in the frontmatter are not proposed, and the file is rewritten with Paraph's values. Committed edits stay recoverable from Git history, but uncommitted ones are lost. **Commit local edits in the work tree before every sync.**
2. **Push (Paraph to Git).** Every document in scope is rendered to its file. Renamed or moved documents move their files. Trashed documents have their tracked file removed, along with folders that become empty. Paraph then stages only the files it manages and the manifest, and commits them as the sync author. `--push` also pushes the commit to the remote.

Files the sync skips:

- Hidden files and directories, symlinks, and any `README.md`.
- A file whose `paraph_id` belongs to a document outside the scope.
- Invalid content, such as Markdown that does not fit the schema. It is reported and left untouched.

Deleting a file in Git does not delete the document. The next push writes the file back. To remove a document, move it to the trash in Paraph.

## Usage

```sh
paraph git-sync --config /etc/paraph/config.toml \
  --repo /srv/docs-repo \
  --team platform \
  --branch paraph-sync \
  --push
```

| Flag | Default | Meaning |
| :--- | :--- | :--- |
| `--repo <path>` | required | An existing Git work tree |
| `--config <path>` | | Same configuration as `paraph serve` |
| `--team <slug>` | personal scope | Team to sync |
| `--direction both\|pull\|push` | `both` | `pull` imports file changes only and commits nothing. `push` writes files only |
| `--branch <name>` | current branch | Check out, or create, this branch first |
| `--remote <name>` | `origin` | Remote for `--push` |
| `--push` | off | Push the sync commit to the remote |
| `--author-name`, `--author-email` | `Paraph Sync`, `paraph-sync@localhost` | Commit author and suggestion author |
| `--dry-run` | off | Print the plan without writing files, the database, or Git |

The command prints a JSON report on stdout with `created`, `updated`, `conflicts`, `createdFolders`, `written`, `deleted`, `skipped`, `commit`, and `pushed`.

Before each run:

- Commit any local edits in the work tree. The sync reads files as they are on disk, and a conflict rewrites the file with Paraph's accepted version, so only committed edits can be recovered from Git history.
- Run `git pull` if others push to the remote. `git-sync` does not fetch or merge.
- With `--dry-run`, check out the intended branch yourself. A dry run never switches branches, so `--dry-run --branch <name>` previews the branch that is currently checked out, not `<name>`.

## Running alongside the server

`git-sync` writes to the database directly. A writing run takes an exclusive database lock, and a running `paraph serve` holds that lock shared, so the two never write at once. If the server is running, a writing run exits with `DATABASE_BUSY`.

The usual pattern is a short maintenance window:

```sh
systemctl stop paraph
sudo -u paraph git -C /srv/docs-repo status --short   # must be empty
sudo -u paraph git -C /srv/docs-repo pull --ff-only
sudo -u paraph paraph git-sync --config /etc/paraph/config.toml \
  --repo /srv/docs-repo --team platform --push
systemctl start paraph
```

`--dry-run` takes no locks and opens the database read-only, so you can preview a sync while the server runs.

A lock on the repository also stops two syncs of the same work tree from overlapping.

## Safety

- Document paths are checked component by component. They must stay inside the work tree, outside Git’s private directory, and cannot follow symlinks.
- Push checks the exact bytes of tracked files. An edit, including an extra frontmatter field, holds the write until pull has read it. Push also compares a destination with its owner’s checked bytes when their names differ only by case.
- Before inserting a new document, pull records its ID and source hashes in `paraph-sync-imports.json` in the work tree’s private Git directory. If pull stops before publishing the manifest, the next run on that checkout and scope recovers the imported document by ID.
- Before replacing files, push saves their original contents and intended ownership in `paraph-sync-recovery.json` inside the work tree’s private Git directory. Before publishing the manifest it also records obsolete paths and their expected hashes. If a run stops, the next writing push or pull restores interrupted writes or finishes cleanup for the published manifest. Recovery checks the checkout and, before replaying cleanup, the published manifest’s hash. A mismatch leaves the recovery record and files in place. Check out the branch and commit named in the error, restore any stashed sync changes, and rerun. To abandon recovery, inspect the work tree and remove the recovery record at the path in the error. A retry compares bytes before restoring or deleting a file. Git commits resume once recovery finishes.
- A process that keeps an old file descriptor open and writes to the displaced inode after sync’s final comparison can lose that write. If another process edits the manifest between sync’s final comparison and the rename that publishes the new manifest, sync can overwrite that edit.
- Push accepts the bytes from the latest pull and the current canonical bytes if sync previously read or wrote them. Cleanup deletes a file only while its bytes still match the version accepted during planning.
- Each document write checks that the document's snapshot and WAL did not change since the run read it.
- Other staged changes in the work tree stay out of the sync commit.

## Wiki-links

`[[slug]]` and `/d/<slug>` links between documents survive the round trip unchanged. After a pull, Paraph refreshes the backlinks of every document the run touched, including links between documents created in the same run.

Importing Markdown removes bracket escapes, so prose written as `\[\[slug\]\]` exports as `[[slug]]`. Use an inline code span to keep the example out of backlinks. For older documents, the index recognizes a previously escaped wiki-link once Paraph saves the accepted Markdown with literal brackets. Existing index entries persist until the next refresh.
