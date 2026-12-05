# Contributing to Paraph

Bug reports, fixes, documentation, and focused features are welcome. For a large change, open an issue first so we can agree on the approach before you write the code. Report security issues privately as described in [SECURITY.md](SECURITY.md).

## Develop

```sh
nix develop
just web-install
just build
PARAPH__AUTH__DEV_OPEN_ACCESS=true cargo run -p paraph-server -- serve
```

Open <http://127.0.0.1:8080>. Development access skips sign-in and only works on a loopback address. The server serves the built app from `web/dist`, so rerun `just web-build` after frontend changes.

Without Nix, install the versions pinned in [`.github/workflows/ci.yml`](.github/workflows/ci.yml), plus PostgreSQL for the integration tests and Chromium for the end-to-end suites.

Run `just check` before you open a pull request. It also runs the Chromium end-to-end suites in `scripts/`, which CI does not.

[docs/architecture.md](docs/architecture.md) explains how the pieces fit.

## Guidelines

- **Keep both runtimes in step.** Document rules belong in `paraph-core`, so the browser and the server run the same code. Do not reimplement them in TypeScript.
- **Keep both databases in step.** A schema change needs a SQLite and a PostgreSQL migration, and tests that run against both.
- **Test through the public surface.** Prefer integration tests that drive the HTTP API, WebSocket, or CLI with real databases. A bug fix comes with a test that fails without it.
- **Keep dependencies small.** Explain any new crate or npm package in the pull request.
- **Keep the UI quiet.** Follow [docs/design.md](docs/design.md): no helper text that restates a label, no em dashes in UI copy.
- **Keep the web app typed and its transport in one place.** No `any` and no `as unknown as`. Components call `web/src/api/client.ts`; they never use `fetch` or `WebSocket` directly.

## Commits and pull requests

- Write commit messages in the [Conventional Commits](https://www.conventionalcommits.org) style used in the history, for example `fix(export): keep attachment names unique`.
- Sign your commits.
- Keep each pull request to one concern, and describe what changed and how you checked it.

## License

Paraph is licensed under the [GNU Affero General Public License v3.0](LICENSE). By contributing, you agree that your contributions are licensed under the same terms. `packages/loro-prosemirror` keeps its upstream MIT license.
