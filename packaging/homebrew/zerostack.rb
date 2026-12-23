class Zerostack < Formula
  desc "Minimalistic coding agent written in Rust, optimized for memory footprint and performance"
  homepage "https://github.com/sebahrens/mini-agent"
  version "1.12.5"
  license "GPL-3.0-only"

  on_macos do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.5/mini-agent-x86_64-apple-darwin.tar.gz"
      sha256 "c52ed6fbd37e11c3aa64f1eda181d39485ef26ea9568241808e4b28710dc267b"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.5/mini-agent-aarch64-apple-darwin.tar.gz"
      sha256 "35e221dc2b2f0167e29df7d8a03416c8d703ddd8c5b0dd1fbe73491028dc674a"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.5/mini-agent-x86_64-unknown-linux-musl.tar.gz"
      sha256 "20960224a5641718c5c862b6498940b33e322d2fdd926e73e46aae961feaa970"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.5/mini-agent-aarch64-unknown-linux-musl.tar.gz"
      sha256 "247a12f35218dcd8fc127b3fe3777fe7dfcf7dd4dc0204a5870a714cc634dde8"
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
