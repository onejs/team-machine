import { limesync } from 'limesync/data/bun'
import { realpathSync } from 'node:fs'
import { resolve } from 'node:path'
import type { OneProjectOptions } from 'one'
import nativeApp, { conformanceBuild } from './app.config.ts'
import { workspaceRouteIgnores } from './routeIgnores'

const framework = process.env.ONE_V3_ROOT ? realpathSync(resolve(process.env.ONE_V3_ROOT)) : undefined
const releaseMetadata = resolve(import.meta.dir, 'interface/platform/ota-build-metadata.ts')
const isProductionBuild = process.env.NODE_ENV === 'production'
const fixtureFlag = (key: string) => {
  const v = process.env[key]?.toLowerCase()
  return v === '1' || v === 'true'
}
const fixtureBuild =
  conformanceBuild ||
  fixtureFlag('VITE_TM_FIXTURE_ONLY') ||
  fixtureFlag('TM_FIXTURE_ONLY') ||
  fixtureFlag('EXPO_PUBLIC_TM_FIXTURE_ONLY') ||
  fixtureFlag('VITE_TM_FIXTURE') ||
  fixtureFlag('TM_FIXTURE') ||
  fixtureFlag('VITE_TM_FIXTURE_ROWS') ||
  fixtureFlag('TM_FIXTURE_ROWS') ||
  fixtureFlag('ONE_PUBLIC_TM_DEMO')
const stripFixtures = isProductionBuild && !fixtureBuild
const fixtureDataRoot = resolve(import.meta.dir, 'features/tm')
const { name: _nativeName, displayName, scheme, version, icon, ...nativeOnlyApp } = nativeApp
const appSchemes = Array.isArray(scheme) ? scheme : [scheme]

export const oneOptions = {
  app: {
    name: displayName,
    scheme: appSchemes[0],
    version,
    icon,
  },
  ...(framework && {
    alias: {
      ios: {
        'one/code': resolve(framework, 'packages/one-v3/src/code/index.native.ts'),
        'one/skin': resolve(framework, 'packages/one-v3/src/skin/index.tsx'),
      },
    },
  }),
  bun: {
    plugins: [
      limesync({ dir: 'features/tm/data', tsconfig: 'tsconfig.data.json' }),
      {
        name: 'team-machine-qa-catalog',
        setup(build) {
          // the QA checkpoint catalog ships only in conformance builds.
          if (conformanceBuild) return
          build.onLoad({ filter: /\/fixtures\/checkpoint-manifest\.json$/ }, () => ({
            contents: 'export default { entries: [] }',
            loader: 'js',
          }))
        },
      },
      {
        name: 'team-machine-strip-fixtures',
        setup(build) {
          // android includes an offline demo for people who have not paired a machine.
          if (!stripFixtures || process.env.ONE_PLATFORM === 'android') return
          const stubs = new Map<string, string>([
            [
              resolve(fixtureDataRoot, 'demoFixture.ts'),
              'export const DEMO_STREAM_SESSIONS = []; export const DEMO_ACTIVITY_LIMIT = 501; export const DEMO_STREAM_TEXTS = []; export const demoTaskRows = () => []; export const demoAnswer = () => ""; export const buildDemoFixture = () => null;',
            ],
            [
              resolve(fixtureDataRoot, 'demoWorkspace.ts'),
              'export const DEMO_QUESTION = ""; export default {};',
            ],
            [
              resolve(fixtureDataRoot, 'fixtureRows.ts'),
              'export const fixtureSessionScale = () => 0; export const fixtureShareInboxRow = () => null; export const fixtureSessions = () => []; export const buildFixtureRows = () => null;',
            ],
            [
              resolve(fixtureDataRoot, 'fixtureShareAssets.ts'),
              'export const FRAME_CHART_DIMENSIONS = { width: 420, height: 172 }; export const FRAME_CHART = ""; export const fixtureTextUrl = () => ""; export const fixtureReadmeUrl = ""; export const fixtureSampleFiles = {}; export const fixtureLogUrl = "";',
            ],
            [
              resolve(fixtureDataRoot, 'mock.ts'),
              'export const PARTICIPANTS = {}; export const MACHINES = {}; export const FIXTURE_NOW_MS = 0; export const SESSIONS = {}; export const SITES = []; export const TREES = {}; export const PROJECT_BRANCHES = {}; export const PROJECTS = []; export const CHANGED_FILES = []; export const SESSION_GIT_ACTIVITY = {}; export const CONVERSATION = []; export const ACTIVITY = []; export const ACTIVITY_BY_SESSION = {}; export const scaleActivity = () => []; export const FILE_TREE = [];',
            ],
          ])
          build.onLoad(
            { filter: /\/features\/tm\/(?:demoFixture|demoWorkspace|fixtureRows|fixtureShareAssets|mock)\.ts$/ },
            ({ path }) => {
              const contents = stubs.get(resolve(path))
              if (contents !== undefined) return { contents, loader: 'js' }
            },
          )
        },
      },
      {
        name: 'team-machine-build-metadata',
        setup(build) {
          // per-build values would invalidate every module as compiler defines.
          build.onLoad({ filter: /\/ota-build-metadata\.ts$/ }, ({ path }) => {
            if (path !== releaseMetadata) return
            return {
              contents: [
                `export const buildCommit = ${JSON.stringify(process.env.__TM_BUILD_COMMIT__ ?? null)}`,
                `export const buildReleaseNotes = ${process.env.__TM_BUILD_NOTES__ ?? 'null'}`,
              ].join('\n'),
              loader: 'js',
            }
          })
        },
      },
    ],
  },
  setupFile: { native: './setup.native.ts', macos: './setup.macos.ts', client: './setup.web.ts' },
  router: {
    restore: true,
    linking: { scheme: appSchemes },
    ignoredRouteFiles: [
      ...(workspaceRouteIgnores(process.env.ONE_PLATFORM) ?? []),
      ...(process.env.TM_FIXTURE_ONLY === '1' ? [] : ['phone-chat-test.tsx']),
      ...(stripFixtures ? ['dev/**'] : []),
    ],
  },
  react: { compiler: true },
  nativeCompiler: {
    iosNitroModules: ['node_modules/limesync/native'],
  },
  native: {
    app: nativeOnlyApp,
    css: true,
    // the pinned one needs its kotlin files listed; newer ones find them from imports and drop the option
    ...{ androidModules: { sources: ['native/SignInReturn/SignInReturn.kt'] } },
    ...((process.env.TM_ONE_STANDALONE_IOS === '1' ||
      process.env.TM_ONE_STANDALONE_ANDROID === '1') && { reactNative: false }),
  },
  web: { defaultRenderMode: 'spa' },
  // touch screens get the phone's roomy rows, mouse and trackpad the compact source
  // list; compact is a phone-width window, where the tab bar replaces the sidebar
  style: { media: { touch: '(pointer: coarse)', compact: '(max-width: 767px)' } },
} satisfies OneProjectOptions

export default oneOptions
