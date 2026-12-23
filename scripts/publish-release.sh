#!/usr/bin/env bash
# Run from the default branch in the publish job, after all builds have passed.
set -euo pipefail

tag=${GITHUB_REF_NAME:?}
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo 'Expected vX.Y.Z' >&2; exit 1; }
version=${tag#v}
commit=$(git rev-parse "refs/tags/$tag^{commit}")
if [[ "$commit" != "$(git rev-parse "${GITHUB_SHA:?}^{commit}")" ]] || ! git merge-base --is-ancestor "$commit" HEAD; then
  echo 'The tag moved or its commit is not on the default branch' >&2
  exit 1
fi

formula=Formula/novi.rb
current=$(awk -F '"' '/^  version "/ { print $2 }' "$formula")
if [[ -z "$current" || "$(printf '%s\n' "$current" "$version" | sort -V | tail -1)" != "$version" ]]; then
  echo "Refusing to replace Homebrew version $current with $version" >&2
  exit 1
fi

mac="novi-$tag-macos-universal.tar.gz"
assets=("$mac" "novi-$tag-linux-x86_64.tar.gz" "novi-$tag-linux-arm64.tar.gz")
(
  cd dist
  # Retry after a failed formula push using the published bytes, never a rebuild.
  if draft=$(gh release view "$tag" --json isDraft --jq '.isDraft'); then
    if [[ "$draft" != false ]]; then
      echo 'Release is still a draft. Check its assets before retrying.' >&2
      exit 1
    fi
    mkdir published
    gh release download "$tag" --pattern SHA256SUMS --pattern 'novi-*.tar.gz' --dir published
    cd published
    sha256sum "${assets[@]}" | diff -u SHA256SUMS -
    cp SHA256SUMS ..
  else
    sha256sum "${assets[@]}" > SHA256SUMS
    gh release create "$tag" --verify-tag --generate-notes --title "novi $tag" "${assets[@]}" SHA256SUMS
  fi
)
sha=$(awk -v file="$mac" '$2 == file { print $1 }' dist/SHA256SUMS)
[[ "$sha" =~ ^[a-f0-9]{64}$ ]]
repo="https://github.com/${GITHUB_REPOSITORY:?}"
cat > "$formula" <<EOF
class Novi < Formula
  desc "Terminal coding assistant written in Rust"
  homepage "$repo"
  url "$repo/releases/download/$tag/$mac"
  version "$version"
  sha256 "$sha"

  depends_on :macos

  def install
    bin.install "novi"
    pkgshare.install "LICENSE-FreeHand", "LICENSE-pi-mono"
  end

  test do
    assert_equal "novi #{version}", shell_output("#{bin}/novi --version").strip
  end
end
EOF

if ! git diff --quiet -- "$formula"; then
  git -c user.name='github-actions[bot]' -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
    commit -m "brew: update novi to $tag" -- "$formula"
  git push origin HEAD
fi
