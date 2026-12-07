import { defineConfig } from 'limesync/data'

export default defineConfig({
  instances: {
    default: {
      dir: '.',
      supportTables: ['cloud_source_cursor'],
    },
  },
})
