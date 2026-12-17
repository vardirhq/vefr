# Releasing

Releases are built by [`.github/workflows/release.yml`](../.github/workflows/release.yml)
when a release is published on GitHub. The workflow attaches the binaries to
that release.

## Cutting a release

1. Update `version` in `Cargo.toml`, and run `cargo build` so `Cargo.lock` follows.
2. In `CHANGELOG.md`, move the `[Unreleased]` entries into a new
   `## [X.Y.Z] - YYYY-MM-DD` section and update the links at the bottom.
3. Merge that to `main`.
4. On GitHub, draft a new release with a new tag `vX.Y.Z` on `main`, and
   publish it. Or from a shell:

   ```sh
   gh release create vX.Y.Z --target main --title "Vefr X.Y.Z" --notes ""
   ```

Publishing starts the workflow; the files appear on the release when it
finishes (about ten minutes). Notes you write on GitHub are kept; if you leave
them empty, the workflow fills them in from the changelog. Mark it as a
pre-release on GitHub if it is one. Saving a draft doesn't start anything:
only publishing does.

To build the files again for an existing release (a failed build, say), run
the workflow by hand (Actions → Release → Run workflow) on the tag, or on any
branch with the tag as input:

```sh
gh workflow run release.yml --ref vX.Y.Z      # on the tag
gh workflow run release.yml -f tag=vX.Y.Z     # or with the tag as input
```

Apps that start workflows without inputs (such as Varde) work the same way:
pick the tag as the branch. A re-run replaces the release's files and skips
crates.io if that version is already there.

## What the workflow does

1. **verify**: the release's tag must match `Cargo.toml` and have a `CHANGELOG.md`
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

3. **release**: attaches the archives, `SHA256SUMS` and the Homebrew formula
   (`vefr.rb`, from `packaging/homebrew-formula.sh`) to the release, and fills
   in empty notes from the changelog (`packaging/release-notes.sh`).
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
