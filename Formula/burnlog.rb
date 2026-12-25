class Burnlog < Formula
  desc "Token spend, active hours, context bloat, and ROI profiler for AI coding agents"
  homepage "https://github.com/WillieCubed/burnlog"
  version "1.0.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/WillieCubed/burnlog/releases/download/v#{version}/burnlog-v#{version}-aarch64-apple-darwin.tar.gz"
      # Replace with the SHA256 printed by the release workflow.
      sha256 "REPLACE_WITH_ARM64_MACOS_SHA256"
    else
      url "https://github.com/WillieCubed/burnlog/releases/download/v#{version}/burnlog-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_X86_64_MACOS_SHA256"
    end
  end

  on_linux do
    url "https://github.com/WillieCubed/burnlog/releases/download/v#{version}/burnlog-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "REPLACE_WITH_LINUX_X86_64_SHA256"
  end

  def install
    bin.install "burnlog"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/burnlog --version")
  end
end
