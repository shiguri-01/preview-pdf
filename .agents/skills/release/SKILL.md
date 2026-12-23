---
name: release
description: Release a new version of pvf to crates.io and GitHub Releases.
---

# Release

Publishing is automated. Pushing a `vX.Y.Z` tag runs
`.github/workflows/release.yml`, which tests, builds the release assets,
publishes to crates.io via Trusted Publishing, and creates the GitHub
Release. Never run `cargo publish` manually.

The version number is the maintainer's decision; propose one from the commits
since the last tag if needed.

1. Start from a clean, up-to-date `main` with green CI.
2. Bump `version` in `Cargo.toml`, then run `cargo update --workspace` to
   sync `Cargo.lock`. Only the `preview-pdf` entry should change.
3. Commit as `chore(release): bump version to X.Y.Z`, tag `vX.Y.Z`, and push
   both together: `git push --atomic origin main vX.Y.Z`.
4. Watch the workflow run to completion, then confirm the new version appears
   on crates.io and as a GitHub Release with all three archives and their
   checksums.

To verify the release build without publishing, run the workflow manually
(`workflow_dispatch`) against `main`; it builds the assets and skips both
publish jobs.

If a run fails partway, re-run it: a version already on crates.io is skipped.
Do not move or delete a pushed tag, and do not reuse a published version
number; fix forward with a new version instead.
