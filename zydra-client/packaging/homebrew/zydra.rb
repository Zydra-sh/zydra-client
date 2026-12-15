# SPDX-License-Identifier: AGPL-3.0-only
# packaging/render.sh fills the @...@ fields. The rendered file is
# Formula/zydra.rb in the tap repository Zydra-sh/homebrew-tap:
#   brew install zydra-sh/tap/zydra
# It installs the release archives (the signed binary on macOS once the
# Apple secrets are set), so the tap needs no bottles.
class Zydra < Formula
  desc "Multiplexer locally. Desktop at ssh zydra.sh"
  homepage "https://zydra.sh"
  license "AGPL-3.0-only"

  on_macos do
    on_arm do
      url "https://github.com/@REPO@/releases/download/v@VERSION@/zydra-client-aarch64-apple-darwin.tar.xz"
      sha256 "@SHA256:zydra-client-aarch64-apple-darwin.tar.xz@"
    end
    on_intel do
      url "https://github.com/@REPO@/releases/download/v@VERSION@/zydra-client-x86_64-apple-darwin.tar.xz"
      sha256 "@SHA256:zydra-client-x86_64-apple-darwin.tar.xz@"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/@REPO@/releases/download/v@VERSION@/zydra-client-aarch64-unknown-linux-musl.tar.xz"
      sha256 "@SHA256:zydra-client-aarch64-unknown-linux-musl.tar.xz@"
    end
    on_intel do
      url "https://github.com/@REPO@/releases/download/v@VERSION@/zydra-client-x86_64-unknown-linux-musl.tar.xz"
      sha256 "@SHA256:zydra-client-x86_64-unknown-linux-musl.tar.xz@"
    end
  end

  def install
    bin.install "zydra"
    # Homebrew copies LICENSE and README.md into the keg itself.
    doc.install "THIRD_PARTY.txt"
  end

  test do
    # "zydra VERSION", with " (local desktop preview)" while it is one.
    assert_match "zydra #{version}", shell_output("#{bin}/zydra --version")
  end
end
