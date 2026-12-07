import type { ApplicationTransaction } from 'limesync'
import type { SyncSql } from 'limesync/cloudflare/sync'

export const CLOUD_SPEND_WINDOW_MS = 5 * 60_000
export const CLOUD_SPEND_WINDOW_UNITS = 10_000
export const CLOUD_SPEND_DAY_MS = 24 * 60 * 60_000
export const CLOUD_SPEND_DAY_UNITS = 100_000

const TABLE = '_agentbus_cloud_spend_guard'
const CONFIG_TABLE = '_agentbus_cloud_spend_config'

type SpendGuardRow = {
  window_started_ms: number
  window_units: number
  day_started_ms: number
  day_units: number
}

type SpendGuardLimits = {
  windowMs: number
  windowUnits: number
  dayMs: number
  dayUnits: number
}

type SpendStateRow = {
  guard_window_started_ms: number | null
  guard_window_units: number | null
  guard_day_started_ms: number | null
  guard_day_units: number | null
  config_window_units: number | null
  config_day_units: number | null
  config_updated_at_ms: number | null
  config_updated_by: string | null
}

export type CloudSpendStatus = {
  source: 'compiled-default' | 'operator-override'
  limits: SpendGuardLimits
  usage: {
    windowStartedMs: number
    windowUnits: number
    dayStartedMs: number
    dayUnits: number
  }
  retryAtMs: {
    window: number | null
    day: number | null
  }
  updatedAtMs: number | null
  updatedBy: string | null
}

const DEFAULT_LIMITS = Object.freeze({
  windowMs: CLOUD_SPEND_WINDOW_MS,
  windowUnits: CLOUD_SPEND_WINDOW_UNITS,
  dayMs: CLOUD_SPEND_DAY_MS,
  dayUnits: CLOUD_SPEND_DAY_UNITS,
})

export class CloudSpendBudgetExceededError extends Error {
  readonly details: {
    error: 'cloudSpendBudgetExceeded'
    window: 'fiveMinutes' | 'day'
    used: number
    attempted: number
    limit: number
    retryAtMs: number
  }

  constructor(
    window: 'fiveMinutes' | 'day',
    used: number,
    attempted: number,
    limit: number,
    retryAtMs: number,
  ) {
    super(
      `cloud spend budget exceeded for ${window}: ${used} used + ${attempted} attempted ` +
        `is over ${limit}; writes remain closed until ${new Date(retryAtMs).toISOString()}`,
    )
    this.name = 'CloudSpendBudgetExceededError'
    this.details = {
      error: 'cloudSpendBudgetExceeded',
      window,
      used,
      attempted,
      limit,
      retryAtMs,
    }
  }
}

export function initializeCloudSpendGuard(sql: SyncSql) {
  sql.exec(`CREATE TABLE IF NOT EXISTS ${TABLE} (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    window_started_ms INTEGER NOT NULL,
    window_units INTEGER NOT NULL,
    day_started_ms INTEGER NOT NULL,
    day_units INTEGER NOT NULL
  )`)
  sql.exec(`CREATE TABLE IF NOT EXISTS ${CONFIG_TABLE} (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    window_units INTEGER NOT NULL,
    day_units INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    updated_by TEXT NOT NULL
  )`)
}

export async function reserveCloudSpendBudget(
  sql: Pick<ApplicationTransaction, 'exec' | 'query'>,
  units: number,
  now = Date.now(),
  limits?: SpendGuardLimits,
) {
  if (!Number.isSafeInteger(units) || units < 1) {
    throw new TypeError('cloud spend units must be a positive safe integer')
  }
  if (!Number.isSafeInteger(now) || now < 0) {
    throw new TypeError('cloud spend time must be a non-negative safe integer')
  }
  const state = limits ? undefined : await readCloudSpendState(sql)
  const effectiveLimits = limits ?? state!.config.limits
  for (const [name, value] of Object.entries(effectiveLimits)) {
    if (!Number.isSafeInteger(value) || value < 1) {
      throw new TypeError(`cloud spend ${name} must be a positive safe integer`)
    }
  }

  const row =
    state?.guard ??
    (
      await sql.query<SpendGuardRow>(
        `SELECT window_started_ms, window_units, day_started_ms, day_units
         FROM ${TABLE} WHERE id = 1`,
      )
    )[0]
  const windowStartedMs = Math.floor(now / effectiveLimits.windowMs) * effectiveLimits.windowMs
  const dayStartedMs = Math.floor(now / effectiveLimits.dayMs) * effectiveLimits.dayMs
  const storedWindowStartedMs = row
    ? storedBoundary(
        row.window_started_ms,
        'window_started_ms',
        effectiveLimits.windowMs,
        windowStartedMs,
      )
    : undefined
  const storedWindowUnits = row ? storedUnits(row.window_units, 'window_units') : 0
  const storedDayStartedMs = row
    ? storedBoundary(row.day_started_ms, 'day_started_ms', effectiveLimits.dayMs, dayStartedMs)
    : undefined
  const storedDayUnits = row ? storedUnits(row.day_units, 'day_units') : 0
  validateSpendBoundaries(storedWindowStartedMs, storedDayStartedMs, effectiveLimits)
  const windowUnits = storedWindowStartedMs === windowStartedMs ? storedWindowUnits : 0
  const dayUnits = storedDayStartedMs === dayStartedMs ? storedDayUnits : 0

  if (dayUnits + units > effectiveLimits.dayUnits) {
    throw new CloudSpendBudgetExceededError(
      'day',
      dayUnits,
      units,
      effectiveLimits.dayUnits,
      dayStartedMs + effectiveLimits.dayMs,
    )
  }
  if (windowUnits + units > effectiveLimits.windowUnits) {
    throw new CloudSpendBudgetExceededError(
      'fiveMinutes',
      windowUnits,
      units,
      effectiveLimits.windowUnits,
      windowStartedMs + effectiveLimits.windowMs,
    )
  }

  await sql.exec(
    `INSERT INTO ${TABLE} (
       id, window_started_ms, window_units, day_started_ms, day_units
     ) VALUES (1, ?, ?, ?, ?)
     ON CONFLICT(id) DO UPDATE SET
       window_started_ms = excluded.window_started_ms,
       window_units = excluded.window_units,
       day_started_ms = excluded.day_started_ms,
       day_units = excluded.day_units`,
    [windowStartedMs, windowUnits + units, dayStartedMs, dayUnits + units],
  )
}

export async function inspectCloudSpendBudget(
  sql: Pick<ApplicationTransaction, 'exec' | 'query'>,
  now = Date.now(),
): Promise<CloudSpendStatus> {
  if (!Number.isSafeInteger(now) || now < 0) {
    throw new TypeError('cloud spend time must be a non-negative safe integer')
  }
  const state = await readCloudSpendState(sql)
  const config = state.config
  const limits = config.limits
  const windowStartedMs = Math.floor(now / limits.windowMs) * limits.windowMs
  const dayStartedMs = Math.floor(now / limits.dayMs) * limits.dayMs
  const row = state.guard
  const storedWindowStartedMs = row
    ? storedBoundary(row.window_started_ms, 'window_started_ms', limits.windowMs, windowStartedMs)
    : undefined
  const storedDayStartedMs = row
    ? storedBoundary(row.day_started_ms, 'day_started_ms', limits.dayMs, dayStartedMs)
    : undefined
  validateSpendBoundaries(storedWindowStartedMs, storedDayStartedMs, limits)
  const windowUnits =
    row && storedWindowStartedMs === windowStartedMs
      ? storedUnits(row.window_units, 'window_units')
      : 0
  const dayUnits =
    row && storedDayStartedMs === dayStartedMs ? storedUnits(row.day_units, 'day_units') : 0
  return {
    source: config.source,
    limits,
    usage: { windowStartedMs, windowUnits, dayStartedMs, dayUnits },
    retryAtMs: {
      window: windowUnits >= limits.windowUnits ? windowStartedMs + limits.windowMs : null,
      day: dayUnits >= limits.dayUnits ? dayStartedMs + limits.dayMs : null,
    },
    updatedAtMs: config.updatedAtMs,
    updatedBy: config.updatedBy,
  }
}

export async function setCloudSpendOverride(
  sql: Pick<ApplicationTransaction, 'exec' | 'query'>,
  input: { windowUnits: number; dayUnits: number; updatedAtMs: number; updatedBy: string },
) {
  const { windowUnits, dayUnits, updatedAtMs, updatedBy } = input
  for (const [name, value] of Object.entries({ windowUnits, dayUnits, updatedAtMs })) {
    if (!Number.isSafeInteger(value) || value < 1) {
      throw new TypeError(`cloud spend ${name} must be a positive safe integer`)
    }
  }
  if (!updatedBy || updatedBy.length > 256) {
    throw new TypeError('cloud spend operator identity must be 1 to 256 characters')
  }
  await sql.exec(
    `INSERT INTO ${CONFIG_TABLE} (id, window_units, day_units, updated_at_ms, updated_by)
     VALUES (1, ?, ?, ?, ?)
     ON CONFLICT(id) DO UPDATE SET
       window_units = excluded.window_units,
       day_units = excluded.day_units,
       updated_at_ms = excluded.updated_at_ms,
       updated_by = excluded.updated_by`,
    [windowUnits, dayUnits, updatedAtMs, updatedBy],
  )
}

export async function resetCloudSpendOverride(sql: Pick<ApplicationTransaction, 'exec' | 'query'>) {
  await sql.exec(`DELETE FROM ${CONFIG_TABLE} WHERE id = 1`)
}

async function readCloudSpendState(sql: Pick<ApplicationTransaction, 'query'>) {
  const row = (
    await sql.query<SpendStateRow>(
      `SELECT
         guard.window_started_ms AS guard_window_started_ms,
         guard.window_units AS guard_window_units,
         guard.day_started_ms AS guard_day_started_ms,
         guard.day_units AS guard_day_units,
         config.window_units AS config_window_units,
         config.day_units AS config_day_units,
         config.updated_at_ms AS config_updated_at_ms,
         config.updated_by AS config_updated_by
       FROM (SELECT 1 AS id) singleton
       LEFT JOIN ${TABLE} guard ON guard.id = singleton.id
       LEFT JOIN ${CONFIG_TABLE} config ON config.id = singleton.id`,
    )
  )[0]!
  const guard =
    row.guard_window_started_ms === null
      ? undefined
      : {
          window_started_ms: row.guard_window_started_ms,
          window_units: row.guard_window_units,
          day_started_ms: row.guard_day_started_ms,
          day_units: row.guard_day_units,
        }
  if (row.config_window_units === null) {
    return {
      guard: guard as SpendGuardRow | undefined,
      config: {
        source: 'compiled-default' as const,
        limits: DEFAULT_LIMITS,
        updatedAtMs: null,
        updatedBy: null,
      },
    }
  }
  const windowUnits = storedPositiveUnits(row.config_window_units, 'window_units')
  const dayUnits = storedPositiveUnits(row.config_day_units, 'day_units')
  const updatedAtMs = Number(row.config_updated_at_ms)
  if (!Number.isSafeInteger(updatedAtMs) || updatedAtMs < 1) {
    throw new Error(`cloud spend config has invalid updated_at_ms`)
  }
  if (
    typeof row.config_updated_by !== 'string' ||
    !row.config_updated_by ||
    row.config_updated_by.length > 256
  ) {
    throw new Error(`cloud spend config has invalid updated_by`)
  }
  return {
    guard: guard as SpendGuardRow | undefined,
    config: {
      source: 'operator-override' as const,
      limits: { ...DEFAULT_LIMITS, windowUnits, dayUnits },
      updatedAtMs,
      updatedBy: row.config_updated_by,
    },
  }
}

function storedUnits(value: unknown, column: string) {
  const units = Number(value)
  if (!Number.isSafeInteger(units) || units < 0) {
    throw new Error(`cloud spend guard has invalid ${column}`)
  }
  return units
}

function storedPositiveUnits(value: unknown, column: string) {
  const units = storedUnits(value, column)
  if (units < 1) throw new Error(`cloud spend config has invalid ${column}`)
  return units
}

function storedBoundary(
  value: unknown,
  column: string,
  durationMs: number,
  currentBoundaryMs: number,
) {
  const boundaryMs = Number(value)
  if (
    !Number.isSafeInteger(boundaryMs) ||
    boundaryMs < 0 ||
    boundaryMs % durationMs !== 0 ||
    boundaryMs > currentBoundaryMs
  ) {
    throw new Error(`cloud spend guard has invalid ${column}`)
  }
  return boundaryMs
}

function validateSpendBoundaries(
  windowStartedMs: number | undefined,
  dayStartedMs: number | undefined,
  limits: SpendGuardLimits,
) {
  if (
    windowStartedMs !== undefined &&
    dayStartedMs !== undefined &&
    (windowStartedMs >= dayStartedMs
      ? windowStartedMs - dayStartedMs >= limits.dayMs
      : dayStartedMs - windowStartedMs >= limits.windowMs)
  ) {
    throw new Error('cloud spend guard has inconsistent window boundaries')
  }
}
