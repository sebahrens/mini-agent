class Zerostack < Formula
  desc "Minimalistic coding agent written in Rust, optimized for memory footprint and performance"
  homepage "https://github.com/sebahrens/mini-agent"
  version "1.12.6"
  license "GPL-3.0-only"

  on_macos do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.6/mini-agent-x86_64-apple-darwin.tar.gz"
      sha256 "2b2745442328cb1ecbf65cca827e1f4dbe6854bb9326574bb158aaf9eaff4341"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.6/mini-agent-aarch64-apple-darwin.tar.gz"
      sha256 "c27dda3da9fc4a41318b1efc8f98f56ef01bea51fba953d9a54e9569c587e5f1"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.6/mini-agent-x86_64-unknown-linux-musl.tar.gz"
      sha256 "e5e2d601e8cb7b7124867a4f55ce110d58814c62257c145de9d8ac838d0ca34e"
    else
      url "https://github.com/sebahrens/mini-agent/releases/download/v1.12.6/mini-agent-aarch64-unknown-linux-musl.tar.gz"
      sha256 "e5a2c2c3ff5648c4c165702adb0a55913e943282a49c449b27bd68828861ca1c"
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
