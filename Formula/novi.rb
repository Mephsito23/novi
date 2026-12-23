class Novi < Formula
  desc "Terminal coding assistant written in Rust"
  homepage "https://github.com/Mephsito23/novi"
  url "https://github.com/Mephsito23/novi.git", revision: "0d3794d086b4194e789410ecb3d7c80f37390612"
  version "0.1.0"

  depends_on "rust" => :build
  depends_on :macos

  deny_network_access!

  def fetch
    system "cargo", "fetch", *std_cargo_fetch_args
  end

  def install
    system "cargo", "install", *std_cargo_args
    pkgshare.install "LICENSE-FreeHand", "LICENSE-pi-mono"
  end

  test do
    assert_equal "novi #{version}", shell_output("#{bin}/novi --version").strip
  end
end
