class Novi < Formula
  desc "Terminal coding assistant written in Rust"
  homepage "https://github.com/Mephsito23/novi"
  url "https://github.com/Mephsito23/novi/releases/download/v0.1.1/novi-v0.1.1-macos-universal.tar.gz"
  version "0.1.1"
  sha256 "9ea0f5a2492208d2f20abc020ff9ca9b8ba3e8596e921745db151efdc3440195"

  depends_on :macos

  def install
    bin.install "novi"
    pkgshare.install "LICENSE-FreeHand", "LICENSE-pi-mono"
  end

  test do
    assert_equal "novi #{version}", shell_output("#{bin}/novi --version").strip
  end
end
