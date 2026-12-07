import { join } from 'node:path'

const [tag, directory, ...extra] = process.argv.slice(2)
if (
  !/^v\d+\.\d+\.\d+$/.test(tag ?? '') ||
  !directory ||
  extra.length
) {
  console.error('Usage: bun scripts/release/release-homebrew.ts <vMAJOR.MINOR.PATCH> <release-assets-dir>')
  process.exit(2)
}

const releaseUrl = `https://teammachine.sh/releases/${tag}`
async function releaseAsset(platform: string) {
  const asset = `tm-${platform}`
  const file = join(directory, asset)
  const checksum = (await Bun.file(`${file}.sha256`).text()).trim()
  const hash = new Bun.CryptoHasher('sha256')
  for await (const chunk of Bun.file(file).stream()) {
    hash.update(chunk)
  }
  if (!/^[a-f0-9]{64}$/.test(checksum) || hash.digest('hex') !== checksum) {
    throw new Error(`Checksum mismatch for ${asset}`)
  }
  return { url: `${releaseUrl}/${asset}`, checksum }
}

const [macos, linuxX64, linuxArm64] = await Promise.all([
  releaseAsset('macos-arm64'),
  releaseAsset('linux-x86_64'),
  releaseAsset('linux-arm64'),
])

console.log(`class TeamMachine < Formula
  desc "Run and manage coding agent sessions"
  homepage "https://teammachine.sh"
  version "${tag.slice(1)}"
  license "MIT"

  on_macos do
    depends_on arch: :arm64
    url "${macos.url}", using: :nounzip
    sha256 "${macos.checksum}"
  end

  on_linux do
    on_intel do
      url "${linuxX64.url}", using: :nounzip
      sha256 "${linuxX64.checksum}"
    end
    on_arm do
      url "${linuxArm64.url}", using: :nounzip
      sha256 "${linuxArm64.checksum}"
    end
  end

  def install
    executable = File.basename(stable.url)
    chmod 0755, executable
    bin.install executable => "tm"
  end

  test do
    assert_equal "tm v#{version}", shell_output("#{bin}/tm --version").strip
  end
end`)
