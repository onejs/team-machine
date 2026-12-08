import type { OneProjectOptions } from 'one'

export default {
  web: { defaultRenderMode: 'ssg', inlineLayoutCSS: true },
  router: { root: 'app' },
  skipEnv: true,
} satisfies OneProjectOptions
