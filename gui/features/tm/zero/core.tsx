import { app } from 'limesync:app'
import { registerZqlBuilder } from '../data/queryBuilder'
import { initZqlBuilder } from '../data/queryBuilderInit'

registerZqlBuilder(initZqlBuilder())

export const {
  useQuery,
  getQuery,
  zero,
  zeroEvents,
  preload,
  connectHeadless,
} = app.client
