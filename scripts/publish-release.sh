#!/usr/bin/env bash
# Both jobs run from the default branch and recheck the tag before writing.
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
case ${1:-} in
  publish)
    cd dist
    if draft=$(gh release view "$tag" --json isDraft --jq '.isDraft'); then
      [[ "$draft" == false ]] || { echo 'Release is still a draft' >&2; exit 1; }
      echo "Release $tag already exists; leaving its assets unchanged."
      exit 0
    fi
    sha256sum "${assets[@]}" > SHA256SUMS
    gh release create "$tag" --verify-tag --generate-notes --title "novi $tag" "${assets[@]}" SHA256SUMS
    exit 0
    ;;
  homebrew)
    # Reruns must use the published bytes, not a new build or an expired artifact.
    [[ $(gh release view "$tag" --json isDraft --jq '.isDraft') == false ]] || exit 1
    mkdir dist
    gh release download "$tag" --pattern SHA256SUMS --pattern 'novi-*.tar.gz' --dir dist
    (cd dist && sha256sum "${assets[@]}" | diff -u SHA256SUMS -)
    ;;
  *) echo 'Expected publish or homebrew' >&2; exit 2 ;;
esac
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

bash scripts/arch.sh update "$tag"
recipes=("$formula" aur/novi-bin/PKGBUILD aur/novi-bin/.SRCINFO)
if ! git diff --quiet -- "${recipes[@]}"; then
  git -c user.name='github-actions[bot]' -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
    commit -m "packaging: update Homebrew and AUR recipes to $tag" -- "${recipes[@]}"
  git push origin HEAD
fi
