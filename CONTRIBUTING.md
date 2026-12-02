# Contributing to Paraph

Thanks for your interest. Bug reports, fixes, documentation, and focused features are welcome. For a large change, open an issue first so we can agree on the approach before you write the code.

Report security issues privately as described in [SECURITY.md](SECURITY.md).

## Development environment

The [Nix](https://nixos.org) flake provides every tool at a pinned version: Rust with the `wasm32-unknown-unknown` target, `wasm-bindgen-cli`, `binaryen`, Bun, Node.js, `just`, SQLite, PostgreSQL, and Chromium for the end-to-end suites.

```sh
nix develop
just web-install
```

Without Nix, install the versions pinned in [`.github/workflows/ci.yml`](.github/workflows/ci.yml): Rust 1.99.0, `wasm-bindgen-cli` 0.2.129, `just` 1.58.0, Bun 1.4.2, binaryen (see [`deploy/install-binaryen.sh`](deploy/install-binaryen.sh)), and PostgreSQL 16 for the integration tests.

### Run it locally

```sh
just build
PARAPH__AUTH__DEV_OPEN_ACCESS=true cargo run -p paraph-server -- serve
```

Open <http://127.0.0.1:8080>. Development access skips sign-in and only works on a loopback address. The server serves the built app from `web/dist`, so rerun `just web-build` after frontend changes.

## Checks

| Command | What it runs |
| :--- | :--- |
| `just fmt-check` | `cargo fmt --check` |
| `just clippy` | Builds the web app and WASM, then Clippy with `-D warnings` for native and `wasm32` |
| `just test` | `cargo test --workspace`, including SQLite and PostgreSQL integration tests |
| `just web-typecheck` | `vue-tsc` and `tsc` for `web` and `packages/loro-prosemirror` |
| `just check` | All of the above plus every Chromium end-to-end suite in `scripts/` |

Run `just check` before you open a pull request. CI runs formatting, type checks, Clippy, the test suite, and a Docker image build with a boot check.

## Codebase layout

```
crates/paraph-core      Shared domain logic, native and WASM: schema, GFM projection,
                        Suggest validation, Accept/Reject, Markdown diff, approvals
crates/paraph-server    The paraph binary: axum server, rooms, storage, auth, MCP, CLI
  migrations/           Parallel SQLite and PostgreSQL migrations
  tests/                Integration tests against both databases
packages/loro-prosemirror
                        Fork of loro-dev/loro-prosemirror (MIT) binding ProseMirror to Loro
web                     Vue 3 + Tiptap + CodeMirror 6 app, embedded into the binary
mobile                  Capacitor iOS shell
scripts                 End-to-end suites (Bun + Chromium)
deploy                  Compose, systemd, Caddy, build helpers
docs                    Guides and design documents
site                    Static marketing site for paraph.page
```

[docs/architecture.md](docs/architecture.md) explains how the pieces fit.

## Guidelines

- **Keep both runtimes in step.** Document rules belong in `paraph-core`, so the browser and the server run the same code. Do not reimplement them in TypeScript.
- **Keep both databases in step.** A schema change needs a SQLite and a PostgreSQL migration, and tests that run against both.
- **Test through the public surface.** Prefer integration tests that drive the HTTP API, WebSocket, or CLI with real databases. A bug fix comes with a test that fails without it.
- **Keep dependencies small.** Explain any new crate or npm package in the pull request. Pin versions through `Cargo.lock` and `bun.lock`.
- **Keep the UI quiet.** Follow [docs/design.md](docs/design.md): no helper text that restates a label, no em dashes in UI copy.

## Commits and pull requests

- Write commit messages in the [Conventional Commits](https://www.conventionalcommits.org) style used in the history, for example `fix(export): keep attachment names unique`.
- Sign your commits. SSH signing is the simplest:

  ```sh
  git config gpg.format ssh
  git config user.signingkey ~/.ssh/id_ed25519.pub
  git config commit.gpgsign true
  ```

  Add the same key to GitHub as a **Signing key** so commits show as verified.
- Keep each pull request to one concern, and describe what changed and how you checked it.

## License

Paraph is licensed under the [GNU Affero General Public License v3.0](LICENSE). By contributing, you agree that your contributions are licensed under the same terms. `packages/loro-prosemirror` keeps its upstream MIT license.
