class Istat < Formula
  desc "Zero-sudo macOS terminal TUI system monitor for Apple Silicon & Intel Macs"
  homepage "https://github.com/OWNER/istat-tui"
  version "0.1.0"
  license "MIT"

  # Update OWNER to your GitHub username/org after pushing the v0.1.0 release
  url "https://github.com/OWNER/istat-tui/releases/download/v#{version}/istat-v#{version}-macos-universal.tar.gz"
  sha256 "91c280f01845ba1061d7579b88b8bdd4ec68d77ab41dda149fd51a7e6253b397"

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
