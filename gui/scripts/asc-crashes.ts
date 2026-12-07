#!/usr/bin/env bun
import { execFileSync } from 'node:child_process'
import { writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const args = process.argv.slice(2)
const listOnly = args.includes('--list')
const submissionIndex = args.indexOf('--submission')
const outputIndex = args.indexOf('--out')
const submissionID = submissionIndex >= 0 ? args[submissionIndex + 1] : undefined
const outputPath = outputIndex >= 0 ? args[outputIndex + 1] : undefined
const bundleID = 'dev.tamagui.agentbus'
const ascApiPath = join(dirname(fileURLToPath(import.meta.url)), 'asc-api.ts')

if ((submissionIndex >= 0 && !submissionID) || (outputIndex >= 0 && !outputPath)) {
  console.error('usage: bun scripts/asc-crashes.ts [--list] [--submission <id>] [--out <path>]')
  process.exit(2)
}

type Build = { id: string; type: string; attributes: { version?: string; uploadedDate?: string } }
type Submission = {
  id: string
  attributes: { createdDate: string; deviceModel: string; osVersion: string; appUptimeInMilliseconds?: number; batteryPercentage?: number; connectionType?: string; comment?: string }
  relationships?: { build?: { data?: { id?: string } } }
}

function ascGet<T>(path: string): T
function ascGet<T>(path: string, options: { allowNotFound: true }): T | null
function ascGet<T>(path: string, { allowNotFound = false } = {}): T | null {
  const output = execFileSync(process.execPath, [ascApiPath, 'GET', path], {
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  })
  const newline = output.indexOf('\n')
  const status = Number(output.slice(0, newline))
  const body = JSON.parse(output.slice(newline + 1))
  if (allowNotFound && status === 404) {
    return null
  }
  if (status < 200 || status >= 300) {
    throw new Error(`App Store Connect returned ${status}: ${JSON.stringify(body)}`)
  }
  return body
}

const apps = ascGet<{ data: { id: string }[] }>(`/v1/apps?filter[bundleId]=${encodeURIComponent(bundleID)}&limit=2`)
if (apps.data.length !== 1) {
  throw new Error(`expected one App Store Connect app for ${bundleID}, found ${apps.data.length}`)
}

const query = new URLSearchParams({
  sort: '-createdDate',
  limit: '20',
  include: 'build',
  'fields[betaFeedbackCrashSubmissions]':
    'createdDate,comment,deviceModel,osVersion,locale,timeZone,architecture,connectionType,appUptimeInMilliseconds,batteryPercentage,appPlatform,devicePlatform,deviceFamily,buildBundleId,crashLog,build',
  'fields[builds]': 'version,uploadedDate',
})
const submissions = ascGet<{ data: Submission[]; included?: Build[] }>(`/v1/apps/${apps.data[0].id}/betaFeedbackCrashSubmissions?${query}`)
const builds = new Map<string | undefined, Build['attributes']>(
  (submissions.included ?? [])
    .filter((item) => item.type === 'builds')
    .map((item) => [item.id, item.attributes] as const)
)

if (listOnly) {
  const rows = submissions.data.map((submission) => {
    const buildID = submission.relationships?.build?.data?.id
    return {
      id: submission.id,
      createdDate: submission.attributes.createdDate,
      build: builds.get(buildID)?.version ?? null,
      device: submission.attributes.deviceModel,
      osVersion: submission.attributes.osVersion,
      uptimeMs: submission.attributes.appUptimeInMilliseconds ?? null,
      comment: submission.attributes.comment,
    }
  })
  console.table(rows)
  process.exit(0)
}

const selected = submissionID
  ? submissions.data.find((submission) => submission.id === submissionID)
  : submissions.data[0]
if (!selected) {
  throw new Error(
    submissionID
      ? `crash submission ${submissionID} was not found in the latest 20 reports`
      : 'App Store Connect returned no TestFlight crash submissions'
  )
}

const crash = ascGet<{ data?: { id?: string; attributes?: { logText?: string } } }>(`/v1/betaFeedbackCrashSubmissions/${selected.id}/crashLog`, {
  allowNotFound: true,
})
const buildID = selected.relationships?.build?.data?.id
const build = builds.get(buildID)
const logText = crash?.data?.attributes?.logText ?? null
const destination = logText
  ? (outputPath ?? `/tmp/team-machine-testflight-crash-${selected.id}.ips`)
  : null
if (destination && logText) {
  writeFileSync(destination, logText, { mode: 0o600 })
}

console.log(
  JSON.stringify(
    {
      submissionID: selected.id,
      createdDate: selected.attributes.createdDate,
      build: build?.version ?? null,
      buildUploadedDate: build?.uploadedDate ?? null,
      device: selected.attributes.deviceModel,
      osVersion: selected.attributes.osVersion,
      appUptimeInMilliseconds: selected.attributes.appUptimeInMilliseconds ?? null,
      batteryPercentage: selected.attributes.batteryPercentage ?? null,
      connectionType: selected.attributes.connectionType ?? null,
      comment: selected.attributes.comment,
      crashLogID: crash?.data?.id ?? null,
      path: destination,
    },
    null,
    2
  )
)
