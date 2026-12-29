# lancache-rs

LAN party download cache in Rust, for Windows and Ubuntu. Read [HANDOFF.md](HANDOFF.md) for why
things are the way they are and what's left.

## Rules

- Caching is the main job: don't slow it down or change its behaviour. Check
  [docs/lancache-compatibility.md](docs/lancache-compatibility.md) before changing DNS or proxy code.
- `src/dashboard.html` and `dashboard/THIRD-PARTY-LICENSES.txt` are generated. Edit `dashboard/`,
  run `npm ci` and `npm run build` there, and commit source and output together.
- Before a pull request: `cargo fmt --all -- --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`.
- Clippy on Windows misses Linux-only code, and some Windows tests need Administrator. Wait for CI
  before merging.
- Versions are `0.0.x`. Merging a new version to `main` publishes it: use `/release`.
