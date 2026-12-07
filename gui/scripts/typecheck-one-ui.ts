import { homedir } from 'node:os'
import { join, relative, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import ts from 'typescript'
import { workspaceRouteIgnores } from '../routeIgnores'
import { nativePersistenceImports } from '../macos/sharedAppModules'

const gui = resolve(import.meta.dirname, '..')
const checkout = resolve(process.argv[2] ?? process.env.ONE_V3_ROOT ?? join(homedir(), 'contrast'))
const { enterOneBun } = await import(
  pathToFileURL(join(checkout, 'scripts/ops/one-v3-release/host-bun.ts')).href
)
await enterOneBun()
const mode = process.argv[3]
if ((mode !== undefined && mode !== '--one-tests' && mode !== '--ios') || process.argv.length > 4) {
  throw new Error('Use typecheck-one-ui.ts [One checkout] [--one-tests | --ios]')
}
const framework = join(checkout, 'packages/one-v3')
const prepare = Bun.spawn([process.execPath, 'run', 'generate'], { cwd: gui, stdout: 'inherit', stderr: 'inherit' })
const cache = join(gui, 'node_modules/.cache/one-check')
// behavior tests run by `one test` import one/test, which only their own pass resolves
const oneTests = 'tests/*.one.test.ts'

async function checkTypeScript(project: string) {
  const compiler = Bun.spawn([
    process.execPath, 'check', '--no-script', '--no-pretty', '-p', project,
  ], { cwd: gui, stdout: 'inherit', stderr: 'inherit' })
  return compiler.exited
}

const output = join(cache, 'types')
const { emitOneAppTypes, packedPath } = await import(
  pathToFileURL(join(checkout, 'scripts/ops/one-v3-release/emit-app-types.ts')).href
)
const generated = join(output, packedPath('packages/one-v3'))
// one/* resolves to the declaration One emits for each package export
const { types }: { types: Map<string, string> } = await emitOneAppTypes(output)
if (await prepare.exited !== 0) process.exit(1)
const oneTypes = new Map([...types].map(([name, file]) => ['one' + name.slice(1), join(output, file)]))
const oneType = (specifier: string) => {
  const file = oneTypes.get(specifier)
  if (!file) throw new Error(`One emitted no declaration for ${specifier}`)
  return file
}

if (mode === '--one-tests') {
  const project = join(cache, 'tsconfig.one-tests.json')
  await Bun.write(project, JSON.stringify({
    extends: join(gui, 'tsconfig.json'),
    compilerOptions: {
      types: ['bun-types'],
      paths: { 'one/test': [oneType('one/test')] },
    },
    include: [join(gui, oneTests)],
  }))
  process.exit(await checkTypeScript(project))
}

const { loadOneOptions, loadProjectRoutes } = await import(
  pathToFileURL(join(checkout, 'packages/one-bundler/src/projectOptions.ts')).href
)
const { routeDeclarations } = await import(
  pathToFileURL(join(checkout, 'packages/one-route-manifest/src/declarations.ts')).href
)
const oneOptions = await loadOneOptions(gui)
const appRoutes = await loadProjectRoutes(gui, oneOptions)
const manifests = (['web', 'ios', 'android', 'macos', 'linux'] as const).map((platform) => {
  return appRoutes.scan({
    platform,
    native: platform !== 'web',
    ignored: workspaceRouteIgnores(platform),
  }).manifest
})
const routeTypes = join(cache, 'routes.d.ts')
await Bun.write(routeTypes, routeDeclarations({
  pages: manifests.flatMap((manifest) => manifest.pages),
  layouts: manifests.flatMap((manifest) => manifest.layouts),
}))

const base = join(gui, 'tsconfig.json')
const config = ts.readConfigFile(base, ts.sys.readFile)
if (config.error) {
  throw new Error(ts.flattenDiagnosticMessageText(config.error.messageText, '\n'))
}
const app = ts.parseJsonConfigFileContent(config.config, ts.sys, gui)
const reactTypes = join(gui, 'node_modules/@types/react')
const paths = {
  ...Object.fromEntries(
    Object.entries(app.options.paths ?? {}).map(([name, entries]) => [
      name,
      entries.map((entry) => resolve(gui, entry)),
    ]),
  ),
  ...Object.fromEntries([...oneTypes].map(([name, file]) => [name, [file]])),
  react: [join(reactTypes, 'index.d.ts')],
  'react/*': [join(reactTypes, '*')],
  'one/native': [join(output, 'packages/one-bundler/src/nativeAppManifest.d.ts')],
}

const browserDefaults = [
  'features/share/shareDownload.ts',
  'interface/tm/MiniWebView.tsx',
  'interface/tm/VideoPreview.tsx',
]
const compilerOptions = {
  paths,
  strictFunctionTypes: true,
  customConditions: [],
  typeRoots: [join(gui, 'node_modules/@types'), join(gui, 'node_modules'), generated],
}
const appConfig = join(cache, 'tsconfig.app.json')
const webConfig = join(cache, 'tsconfig.web.json')
const macConfig = join(cache, 'tsconfig.macos.json')
const linuxConfig = join(cache, 'tsconfig.linux.json')
const macOneTypes = join(cache, 'macos-one.d.ts')
const exclude = [
  'node_modules', 'dist', 'scripts', 'docs-app', 'server', 'macos', 'linux',
  '**/*.macos.ts', '**/*.macos.tsx', '**/*.linux.ts', '**/*.linux.tsx',
  'app/routes.d.ts', oneTests,
]
await Bun.write(appConfig, JSON.stringify({
  extends: [base, join(framework, 'tsconfig/app.json')],
  compilerOptions: {
    ...compilerOptions,
    // Bun, browsers and One provide the streaming web APIs used by the client.
    lib: ['ESNext', 'WebWorker'],
    types: ['bun-types', 'env/universal'],
    moduleSuffixes: ['', '.native', '.ios', '.android'],
    paths: {
      ...paths,
      ...Object.fromEntries(browserDefaults.map((file) => {
        const stem = file.replace(/\.tsx?$/, '')
        return ['~/' + stem, [join(gui, file.replace(/\.tsx?$/, (ext) => '.native' + ext))]]
      })),
    },
  },
  files: [routeTypes],
  include: [join(gui, '**/*')],
  exclude: [...exclude, ...browserDefaults, '**/*.web.ts', '**/*.web.tsx', '**/+html.tsx']
    .map((entry) => join(gui, entry)),
}))
if (mode === '--ios') {
  process.exit(await checkTypeScript(appConfig))
}
await Bun.write(webConfig, JSON.stringify({
  extends: [base, join(framework, 'tsconfig/web.json')],
  compilerOptions: {
    ...compilerOptions,
    types: ['bun-types', 'env/web'],
    moduleSuffixes: ['.web', ''],
  },
  files: [routeTypes],
  include: [...browserDefaults, '**/*.web.ts', '**/*.web.tsx', '**/+html.tsx', 'env.d.ts', 'types/*.d.ts']
    .map((entry) => join(gui, entry)),
  exclude: exclude.map((entry) => join(gui, entry)),
}))
// the One macOS entry re-exports the desktop API from the 'one' root, so the
// Mac pass resolves 'one' through a wrapper that adds it to the app types.
await Bun.write(macOneTypes, [
  `export * from './${relative(cache, oneType('one'))}'`,
  `export * from './${relative(cache, oneType('one/desktop'))}'`,
  '',
].join('\n'))
await Bun.write(macConfig, JSON.stringify({
  extends: [base, join(framework, 'tsconfig/app.json')],
  compilerOptions: {
    ...compilerOptions,
    lib: ['ESNext', 'WebWorker'],
    types: ['bun-types', 'env/universal'],
    // matches the app source resolution in macos/sharedAppModules.ts
    moduleSuffixes: ['.macos', ''],
    paths: {
      ...paths,
      ...Object.fromEntries(nativePersistenceImports.map((specifier) => [
        specifier, [join(gui, specifier.slice(2) + '.native.ts')],
      ])),
      one: [macOneTypes],
      // the macOS bundler supplies the launch connection module.
      'tm-local-token': [join(gui, 'macos/launchConnection.macos.ts')],
    },
  },
  files: [routeTypes],
  include: [join(gui, '**/*')],
  exclude: [
    'node_modules', 'dist', 'scripts', 'docs-app', 'server', 'linux',
    'app/routes.d.ts', oneTests,
    // browser default overridden by features/share/shareDownload.macos.ts and checked by the web pass
    'features/share/shareDownload.ts',
    '**/*.web.ts', '**/*.web.tsx', '**/+html.tsx',
    '**/*.linux.ts', '**/*.linux.tsx',
    '**/*.ios.ts', '**/*.ios.tsx', '**/*.android.ts', '**/*.android.tsx',
    '**/*.native.ts', '**/*.native.tsx',
    'macos/build-v3.ts', 'macos/devEntry.ts', 'macos/nativeDependencies.ts', 'macos/v3.config.ts', 'macos/sharedAppModules.ts',
  ].map((entry) => join(gui, entry)),
}))
await Bun.write(linuxConfig, JSON.stringify({
  extends: [base, join(framework, 'tsconfig/app.json')],
  compilerOptions: {
    ...compilerOptions,
    lib: ['ESNext', 'WebWorker'],
    types: ['bun-types', 'env/universal'],
    moduleSuffixes: ['.linux', ''],
    paths: {
      ...paths,
      one: [macOneTypes],
    },
  },
  files: [routeTypes],
  include: [join(gui, '**/*')],
  exclude: [
    'node_modules', 'dist', 'scripts', 'docs-app', 'server', 'macos',
    'app/routes.d.ts', oneTests,
    'features/share/shareDownload.ts',
    '**/*.web.ts', '**/*.web.tsx', '**/+html.tsx',
    '**/*.macos.ts', '**/*.macos.tsx',
    '**/*.ios.ts', '**/*.ios.tsx', '**/*.android.ts', '**/*.android.tsx',
    '**/*.native.ts', '**/*.native.tsx',
    'linux/package.ts', 'linux/build-v3.ts', 'linux/v3.config.ts',
  ].map((entry) => join(gui, entry)),
}))

const { runCheck } = await import(
  pathToFileURL(join(framework, 'src/check/index.ts')).href
)
const sourceResult = await runCheck({ root: gui, types: false })
for (const project of [appConfig, webConfig, macConfig, linuxConfig]) {
  if (await checkTypeScript(project)) process.exitCode = 1
}
if (sourceResult) process.exitCode = sourceResult
