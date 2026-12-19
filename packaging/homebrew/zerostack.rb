class Zerostack < Formula
  desc "Minimalistic coding agent written in Rust, optimized for memory footprint and performance"
  homepage "https://github.com/sebahrens/mini-agent"
  version "1.12.3"
  license "GPL-3.0-only"

  on_macos do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.3/mini-agent-x86_64-apple-darwin.tar.gz"
      sha256 "b4ef59d1214470d4a7c25d33dff32904acbfdf16000ee454da57a0003b46d235"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.3/mini-agent-aarch64-apple-darwin.tar.gz"
      sha256 "bcd9669ecde7d753ef344af86690f27fd5a5d56f6d90f8dfbd7196a56d17d092"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.3/mini-agent-x86_64-unknown-linux-musl.tar.gz"
      sha256 "ddadde05a5fc09bbcacc6eb0075bb31366241a1706a83aab2ca29cee5fae0826"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.3/mini-agent-aarch64-unknown-linux-musl.tar.gz"
      sha256 "f2ef290f686870adcb5b3c1d27d1246b71180a716d768c872d449f7ae5064e61"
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
