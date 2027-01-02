class Zerostack < Formula
  desc "Minimalistic coding agent written in Rust, optimized for memory footprint and performance"
  homepage "https://github.com/sebahrens/mini-agent"
  version "1.13.1"
  license "GPL-3.0-only"

  on_macos do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.13.1/mini-agent-x86_64-apple-darwin.tar.gz"
      sha256 "dfae0f26784e1fc4a6f5a1c11069e735c0e4b2b7301aed70043e95e7ea77a877"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.13.1/mini-agent-aarch64-apple-darwin.tar.gz"
      sha256 "61f69807efd09f1dcba2b8931ef0a6ced784e7320cb970720d269e6d45727761"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.13.1/mini-agent-x86_64-unknown-linux-musl.tar.gz"
      sha256 "55d83fed1fe7a9e769ab921068f44dcb7172aaa6084e237edb16816f304d2e39"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.13.1/mini-agent-aarch64-unknown-linux-musl.tar.gz"
      sha256 "859c2a5cfdb26dc20fb1a53ec3f65588956dc571f21de259fb3bdb5efbb65268"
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
