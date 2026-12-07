import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, cpSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { availableParallelism } from 'node:os'
import { join, relative } from 'node:path'

function packageInputs(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name)
    return entry.isDirectory() ? packageInputs(path) : [path]
  })
}

export async function prepareGuiIOSPackages(framework: string, gui: string, target: 'ios' | 'ios-simulator') {
  const simulator = target === 'ios-simulator'
  const sdk = simulator ? 'iphonesimulator' : 'iphoneos'
  const arch = simulator ? 'arm64-apple-ios-simulator' : 'arm64-apple-ios'
  const triple = simulator ? 'arm64-apple-ios18.0-simulator' : 'arm64-apple-ios18.0'
  const sdkPath = execFileSync('xcrun', ['--sdk', sdk, '--show-sdk-path'], { encoding: 'utf8' }).trim()
  const terminal = join(gui, 'modules/tm-native/ios')
  const ghosttyFramework = join(gui, 'node_modules/tm-native/ios/Frameworks/GhosttyKit.xcframework')
  const ghosttySlice = simulator ? 'ios-arm64-simulator' : 'ios-arm64'
  const packageNames = ['RoyalVNCKit', 'TeamMachineIOSPackages']
  const packageFiles = ['Package.swift', 'Package.resolved']
  const ghosttyBuild = join(gui, 'scripts/build-ghosttykit-ios.sh')
  const hash = createHash('sha256').update(JSON.stringify([
    triple,
    readFileSync(join(sdkPath, 'SDKSettings.json'), 'utf8'),
    execFileSync('xcrun', ['--sdk', sdk, 'swift', '--version'], { encoding: 'utf8' }),
  ]))
  for (const file of [
    import.meta.path,
    ...packageFiles.map((name) => join(import.meta.dirname, 'ios-v3-packages', name)),
    ...packageInputs(terminal),
    ...packageInputs(join(gui, 'vendor/ghostty')),
    ghosttyBuild,
    join(gui, 'scripts/ghosttykit-zig.sh'),
  ].sort()) {
    hash.update(JSON.stringify([
      relative(gui, file), createHash('sha256').update(readFileSync(file)).digest('hex'),
    ]))
  }
  const inputHash = hash.digest('hex').slice(0, 32)
  const { storedModule } = await import(join(framework, 'packages/peach-engine/core-abi/build/store.ts'))
  let packageSource = 'local cache'
  const cached = await storedModule('team-machine-swift-packages-' + sdk, inputHash, ['manifests'], async (packages: string) => {
    const { loadBuilderR2Credentials, readR2Object, uploadToR2, R2PreconditionFailed } = await import(join(framework, 'packages/peach-engine/scripts/s3.ts'))
    loadBuilderR2Credentials()
    const remote = Boolean(process.env.R2_ENDPOINT && process.env.R2_ACCESS_KEY && process.env.R2_SECRET_KEY)
    const key = `builder-cache/one-ios/team-machine-swift-packages/${sdk}/${inputHash}.tar.gz`
    const bucket = process.env.TM_BUILDER_CACHE_BUCKET ?? 'soot-cf-demo-files'
    const artifact = join(packages, 'artifacts')
    const frameworks = join(artifact, 'Frameworks')
    const swiftModules = join(artifact, 'Modules')
    const includeDirs = ['GhosttyKit', 'FastClusterWrapper', 'MachTaskSelfWrapper', 'CNemoTextProcessing']
      .map((name) => join(artifact, 'Headers', name))
    const resourceNames = ['FluidAudio_LuxTtsG2pResources.bundle', 'CryptoSwift_CryptoSwiftResources.bundle']
    const archive = join(packages, 'packages.tar.gz')
    const bytes = remote ? await readR2Object(key, 60_000, bucket) : undefined
    if (bytes) {
      packageSource = 'fleet cache'
      rmSync(artifact, { recursive: true, force: true })
      mkdirSync(artifact, { recursive: true })
      writeFileSync(archive, bytes)
      try {
        execFileSync('tar', ['-xzf', archive, '-C', artifact])
      } finally {
        rmSync(archive, { force: true })
      }
    } else {
      packageSource = 'Swift build'
      console.log(`Building iOS Swift packages for ${sdk}: ${remote ? 'fleet artifact unavailable' : 'fleet cache credentials unavailable'} (${inputHash.slice(0, 12)})`)
      await buildPackages(packages, frameworks, swiftModules, includeDirs, resourceNames)
      if (remote) {
        try {
          execFileSync('tar', ['-czf', archive, '-C', artifact, '.'])
          await uploadToR2(key, readFileSync(archive), 'application/gzip', undefined, true, bucket)
        } catch (error) {
          if (!(error instanceof R2PreconditionFailed)) console.error(`Could not save iOS Swift packages to fleet cache: ${error}`)
        } finally {
          rmSync(archive, { force: true })
        }
      }
    }
    const manifest = join(packages, 'host-packages.json')
    await Bun.write(manifest, JSON.stringify({
      swiftFlags: [swiftModules, ...includeDirs].flatMap((directory) => ['-I', directory]),
      linkFlags: packageNames.map((name) => join(frameworks, name + '.framework', name)),
      inputs: [
        ...readdirSync(swiftModules).filter((name) => name.endsWith('.swiftmodule'))
          .map((name) => join(swiftModules, name, arch + '.swiftmodule')),
        ...includeDirs.flatMap((directory) => readdirSync(directory)
          .filter((name) => name.endsWith('.h') || name === 'module.modulemap')
          .map((name) => join(directory, name))),
      ],
      resources: [frameworks, ...resourceNames.map((name) => join(artifact, name))],
    }))
    return { manifests: [manifest] }
  })
  console.log(`iOS Swift packages for ${sdk}: ${packageSource} (${inputHash.slice(0, 12)})`)
  return cached.manifests[0]

  async function buildPackages(packages: string, frameworks: string, swiftModules: string, includeDirs: string[], resources: string[]) {
    execFileSync('bash', [ghosttyBuild], { stdio: 'inherit' })
    for (const file of packageFiles) {
      copyFileSync(join(import.meta.dirname, 'ios-v3-packages', file), join(packages, file))
    }
    cpSync(terminal, join(packages, 'Terminal'), { recursive: true })
    const ghostty = join(packages, 'GhosttyKit.xcframework')
    cpSync(ghosttyFramework, ghostty, { recursive: true })
    const swift = [
      'swift', 'build', '--package-path', packages, '--configuration', 'release',
      '--triple', triple, '--sdk', sdkPath, '--disable-keychain', '--disable-automatic-resolution',
    ]
    const swiftEnv = { ...process.env }
    delete swiftEnv.SDKROOT
    execFileSync('xcrun', [
      ...swift, '--product', 'TeamMachineIOSPackages', '--jobs', String(Math.max(1, Number(process.env.TM_EXEC_CPU_CORES) || availableParallelism())),
    ], { stdio: 'inherit', env: swiftEnv })
    const products = execFileSync('xcrun', [...swift, '--show-bin-path'], {
      encoding: 'utf8',
      env: swiftEnv,
    }).trim()

    // one copies package resources into the app root, including this frameworks directory.
    const { writePlist } = await import(join(framework, 'packages/one-v3/src/build/ios/iosAppShell.ts'))
    for (const name of packageNames) {
      const directory = join(frameworks, name + '.framework')
      const binary = join(directory, name)
      mkdirSync(directory, { recursive: true })
      copyFileSync(join(products, `lib${name}.dylib`), binary)
      const royalDependency = name === 'TeamMachineIOSPackages'
        ? ['-change', '@rpath/libRoyalVNCKit.dylib', '@rpath/RoyalVNCKit.framework/RoyalVNCKit']
        : []
      execFileSync('xcrun', [
        'install_name_tool', '-id', `@rpath/${name}.framework/${name}`, ...royalDependency, binary,
      ])
      writePlist(join(directory, 'Info.plist'), {
        CFBundleExecutable: name,
        CFBundleIdentifier: 'dev.tamagui.agentbus.' + name,
        CFBundleName: name,
        CFBundlePackageType: 'FMWK',
        CFBundleShortVersionString: '1.0',
        CFBundleVersion: '1',
        CFBundleSupportedPlatforms: [simulator ? 'iPhoneSimulator' : 'iPhoneOS'],
        MinimumOSVersion: '18.0',
      })
      execFileSync('codesign', ['--force', '--sign', '-', directory])
    }

    const swiftBuild = join(packages, '.build')
    const fluidSources = join(swiftBuild, 'checkouts/FluidAudio/Sources')
    const headers = [
      join(ghostty, ghosttySlice, 'Headers'),
      join(fluidSources, 'FastClusterWrapper/include'),
      join(fluidSources, 'MachTaskSelfWrapper/include'),
      join(products, 'include/CNemoTextProcessing'),
    ]
    for (const [index, source] of headers.entries())
      cpSync(source, includeDirs[index], { recursive: true })
    mkdirSync(swiftModules, { recursive: true })
    for (const name of readdirSync(products).filter((name) => name.endsWith('.swiftmodule')))
      cpSync(join(products, name), join(swiftModules, name), { recursive: true })
    for (const name of resources)
      cpSync(join(products, name), join(frameworks, '..', name), { recursive: true })
  }
}
