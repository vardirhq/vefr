#!/usr/bin/env bash
# Print a Homebrew formula for a release, from its archives.
#
#   packaging/homebrew-formula.sh 0.3.0 dist/ > vefr.rb
#
# `dist/` must hold the macOS and Linux archives built by the release
# workflow (vefr-v<version>-<target>.tar.gz).
set -euo pipefail

version=${1:?usage: $0 VERSION DIST_DIR}
dist=${2:?usage: $0 VERSION DIST_DIR}
repo=${REPO:-vardirhq/vefr}

sha() {
  local file="$dist/vefr-v$version-$1.tar.gz"
  [[ -f $file ]] || { echo "missing $file" >&2; exit 1; }
  if command -v sha256sum >/dev/null; then sha256sum "$file"; else shasum -a 256 "$file"; fi | cut -d' ' -f1
}

url() { echo "https://github.com/$repo/releases/download/v$version/vefr-v$version-$1.tar.gz"; }

# Compute the checksums first, so a missing archive fails the script.
mac_arm=$(sha aarch64-apple-darwin)
mac_intel=$(sha x86_64-apple-darwin)
linux_arm=$(sha aarch64-unknown-linux-musl)
linux_intel=$(sha x86_64-unknown-linux-musl)

cat <<RUBY
class Vefr < Formula
  desc "Web, without the window: a terminal-first web browser"
  homepage "https://github.com/$repo"
  version "$version"
  license "MIT"

  on_macos do
    on_arm do
      url "$(url aarch64-apple-darwin)"
      sha256 "$mac_arm"
    end
    on_intel do
      url "$(url x86_64-apple-darwin)"
      sha256 "$mac_intel"
    end
  end

  on_linux do
    on_arm do
      url "$(url aarch64-unknown-linux-musl)"
      sha256 "$linux_arm"
    end
    on_intel do
      url "$(url x86_64-unknown-linux-musl)"
      sha256 "$linux_intel"
    end
  end

  def install
    bin.install "vefr"
  end

  def caveats
    <<~EOS
      Pages that need JavaScript (--js, --ax) use Chrome, Chromium or Edge.
      Install one, or set VEFR_CHROME to its path.
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/vefr --version")
    html = "<html><head><title>Hi</title></head><body><p>Hello from Vefr</p></body></html>"
    assert_match "Hello from Vefr", pipe_output("#{bin}/vefr read -m -", html)
  end
end
RUBY
