import { zql } from '../queryBuilder'

export const summaryChunksBySession = (args: { session_id: string }) =>
  zql.summary_chunk
    .where('session_id', args.session_id)
    .orderBy('seq', 'asc')
    .limit(50)
