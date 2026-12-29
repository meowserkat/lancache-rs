---
name: release
description: Prepare a lancache-rs release, or check it once installed on the cache PC.
disable-model-invocation: true
---

`/release` prepares the next version. `/release verify` checks an installed one.

## Prepare

1. Start a branch `release-<version>` from the latest `origin/main`. The version is the current
   one in `Cargo.toml` plus one patch.
2. Set the version in `Cargo.toml` and in the `lancache-rs` entry of `Cargo.lock`.
3. In `CHANGELOG.md`, date the section for this version (`## [x.y.z] - YYYY-MM-DD`). If there is
   no "Unreleased" section, write one from `git log` since the last release.
4. Run `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked -- -D warnings` and
   `cargo test --locked`.
5. Commit, push and open a pull request with `gh pr create`. Say that merging it publishes.
6. Don't merge. The user does that once CI passes.

## Verify (on the cache PC, after installing)

- `& "C:\Program Files\lancache-rs\lancache.exe" --version` shows the new version.
- `sc.exe query lancache` shows it running.
- `lancache.exe --config C:\ProgramData\lancache\lancache.toml diagnose` passes.
- `icacls C:\ProgramData\lancache` gives Users read and execute only.
- http://127.0.0.1:9581/api/system shows the settings unchanged.
