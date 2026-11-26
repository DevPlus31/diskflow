# Template: packaging/render.sh fills in @VERSION@ and the checksums for each release,
# and the release workflow pushes the result to DevPlus31/homebrew-tap.
class Diskflow < Formula
  desc "Watch data move through your filesystem in real time"
  homepage "https://github.com/DevPlus31/diskflow"
  version "@VERSION@"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/DevPlus31/diskflow/releases/download/v@VERSION@/diskflow-v@VERSION@-aarch64-apple-darwin.tar.gz"
      sha256 "@SHA256_AARCH64_APPLE_DARWIN@"
    end
    on_intel do
      url "https://github.com/DevPlus31/diskflow/releases/download/v@VERSION@/diskflow-v@VERSION@-x86_64-apple-darwin.tar.gz"
      sha256 "@SHA256_X86_64_APPLE_DARWIN@"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/DevPlus31/diskflow/releases/download/v@VERSION@/diskflow-v@VERSION@-aarch64-unknown-linux-musl.tar.gz"
      sha256 "@SHA256_AARCH64_UNKNOWN_LINUX_MUSL@"
    end
    on_intel do
      url "https://github.com/DevPlus31/diskflow/releases/download/v@VERSION@/diskflow-v@VERSION@-x86_64-unknown-linux-musl.tar.gz"
      sha256 "@SHA256_X86_64_UNKNOWN_LINUX_MUSL@"
    end
  end

  def install
    bin.install "diskflow"
  end

  def caveats
    <<~EOS
      Trace mode (process-to-file links) needs root on macOS:
        sudo diskflow --trace ~/Projects
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/diskflow --version")
  end
end
