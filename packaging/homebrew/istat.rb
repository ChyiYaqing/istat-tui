class Istat < Formula
  desc "Zero-sudo macOS terminal TUI system monitor for Apple Silicon & Intel Macs"
  homepage "https://github.com/OWNER/istat-tui"
  version "0.1.0"
  license "MIT"

  # Update URL and sha256 after publishing a tagged Universal Binary release
  url "https://github.com/OWNER/istat-tui/releases/download/v#{version}/istat-v#{version}-macos-universal.tar.gz"
  sha256 "REPLACE_WITH_RELEASE_TARBALL_SHA256"

  depends_on :macos
  depends_on macos: :ventura

  def install
    bin.install "istat"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/istat --version")
    json_out = shell_output("#{bin}/istat --once --json --window-ms 200")
    assert_match "\"host_arch\"", json_out
    refute_match "\"ssid\"", json_out
  end
end
