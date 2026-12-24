class Novi < Formula
  desc "Terminal coding assistant written in Rust"
  homepage "https://github.com/Mephsito23/novi"
  url "https://github.com/Mephsito23/novi/releases/download/v0.1.0/novi-v0.1.0-macos-universal.tar.gz"
  version "0.1.0"
  sha256 "73bd1109b63d24bd552ac6251d16c5270e529bb62c1b0fc2b83243c3cb181b40"

  depends_on :macos

  def install
    bin.install "novi"
    pkgshare.install "LICENSE-FreeHand", "LICENSE-pi-mono"
  end

  test do
    assert_equal "novi #{version}", shell_output("#{bin}/novi --version").strip
  end
end
