# Releasing

Releases are built by [`.github/workflows/release.yml`](../.github/workflows/release.yml)
when a version tag is pushed.

## Cutting a release

1. Update `version` in `Cargo.toml`, and run `cargo build` so `Cargo.lock` follows.
2. In `CHANGELOG.md`, move the `[Unreleased]` entries into a new
   `## [X.Y.Z] - YYYY-MM-DD` section and update the links at the bottom.
3. Merge that to `main`, then tag the merge and push the tag:

   ```sh
   git tag vX.Y.Z origin/main
   git push origin vX.Y.Z
   ```

A tag with a suffix (`v0.4.0-rc.1`) becomes a pre-release.

If the release already exists (made by hand on GitHub along with the tag),
the workflow adds its files to it, and fills in the notes only if they're
empty. To build the files again for an existing tag, run the workflow by hand
(Actions → Release → Run workflow) with the tag, or:

```sh
gh workflow run release.yml -f tag=vX.Y.Z
```

## What the workflow does

1. **verify**: the tag must match `Cargo.toml` and have a `CHANGELOG.md`
   section; then fmt, clippy and the tests.
2. **build**: release binaries for five targets, each smoke-tested (`--version`,
   and reading a page from stdin) and packaged with the README, license and
   changelog:

   | Target                       | Runner             | Archive  |
   | ---------------------------- | ------------------ | -------- |
   | `x86_64-unknown-linux-musl`  | `ubuntu-latest`    | `.tar.gz` (static) |
   | `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` | `.tar.gz` (static) |
   | `x86_64-apple-darwin`        | `macos-latest`     | `.tar.gz` |
   | `aarch64-apple-darwin`       | `macos-latest`     | `.tar.gz` |
   | `x86_64-pc-windows-msvc`     | `windows-latest`   | `.zip`    |

3. **release**: a GitHub release with the archives, `SHA256SUMS`, the
   Homebrew formula (`vefr.rb`, from `packaging/homebrew-formula.sh`) and the
   changelog section as notes (`packaging/release-notes.sh`).
4. **crates-io**: `cargo publish`, if the `CARGO_REGISTRY_TOKEN` secret is set.
5. **homebrew**: commits `vefr.rb` to the tap, if the `HOMEBREW_TAP_TOKEN`
   secret is set.

The last two are skipped with a notice when their secret is missing, so a
release works before they're set up.

## One-time setup

- **crates.io:** create an API token at <https://crates.io/settings/tokens>
  with the `publish-new` and `publish-update` scopes, and add it as the
  repository secret `CARGO_REGISTRY_TOKEN`.
- **Homebrew tap:** create the repository `vardirhq/homebrew-tap` (Homebrew
  finds `brew install vardirhq/tap/vefr` there). Add a fine-grained token with
  *Contents: read and write* on that repository as the secret
  `HOMEBREW_TAP_TOKEN`. To use another tap, set the repository variable
  `HOMEBREW_TAP` to its `owner/name`.

`cargo binstall vefr` needs no setup: `Cargo.toml` tells it where the release
archives are.
