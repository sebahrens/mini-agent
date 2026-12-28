class Zerostack < Formula
  desc "Minimalistic coding agent written in Rust, optimized for memory footprint and performance"
  homepage "https://github.com/sebahrens/mini-agent"
  version "1.13.0"
  license "GPL-3.0-only"

  on_macos do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.13.0/mini-agent-x86_64-apple-darwin.tar.gz"
      sha256 "da2fc4ab1546e3d2dfcbdd2d58780037bf97064b63db91864d40ea22f9ceee61"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.13.0/mini-agent-aarch64-apple-darwin.tar.gz"
      sha256 "4767df3cf34b5e74a343caafff8ff1554d6bac5b248fc8efbcfa30894ea83695"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.13.0/mini-agent-x86_64-unknown-linux-musl.tar.gz"
      sha256 "a6f286c001e70b0126e9ca21786ee8a12718fe9d261fef78ebe3ff95d9f50e40"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.13.0/mini-agent-aarch64-unknown-linux-musl.tar.gz"
      sha256 "85666f3507eca4e9e1dcdcbd27eff44cdad1dca04614f654b410fa3d0fea45bb"
    end
  end

  def install
    bin.install "mini-agent"
    pkgshare.install "LICENSE", "NOTICE", "SOURCE.md"
    # Archives before 1.9.5 predate the third-party licence inventory.
    pkgshare.install "THIRD_PARTY_LICENSES" if File.exist?("THIRD_PARTY_LICENSES")
  end

  test do
    assert_match(/^mini-agent /, shell_output("#{bin}/mini-agent --version"))
  end
end
