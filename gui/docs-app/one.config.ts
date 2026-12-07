import type { OneProjectOptions } from 'one'

export default {
  web: { defaultRenderMode: 'ssg' },
  router: { root: 'app' },
  skipEnv: true,
} satisfies OneProjectOptions
