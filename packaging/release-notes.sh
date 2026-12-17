#!/usr/bin/env bash
# Print the CHANGELOG.md section for a version, as release notes.
#
#   packaging/release-notes.sh 0.3.0
set -euo pipefail

version=${1:?usage: $0 VERSION}
changelog=${2:-CHANGELOG.md}

notes=$(awk -v v="$version" '
  index($0, "## [" v "]") == 1 { on = 1; next }
  on && /^## \[/ { exit }
  on { print }
' "$changelog")

if [[ -z ${notes//[[:space:]]/} ]]; then
  echo "no notes for $version in $changelog" >&2
  exit 1
fi
printf '%s\n' "$notes"
cat <<EOF

## Install

\`\`\`sh
cargo install vefr                 # from source
cargo binstall vefr                # or this release's binary
brew install vardirhq/tap/vefr     # macOS and Linux
\`\`\`

Or download the archive for your system below (\`SHA256SUMS\` has the checksums).
Pages that need JavaScript (\`--js\`, \`--ax\`) also need Chrome, Chromium or Edge.
EOF
