import type { SessionRow } from '../tm/zeroSchema'

export function summarizeSessionRoster<R>(rows: readonly SessionRow[], result: R) {
  return {
    count: rows.length,
    result,
  }
}
