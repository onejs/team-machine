// attaches a version's newest App Store build, sets What's New from whats-new.txt and, with --submit, sends it to App Review.
// usage: bun scripts/app-store-submit.ts <version> [--submit]. safe to rerun.
import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'

const APP = '6778793243'
const [version, flag] = process.argv.slice(2)
if (!/^\d+\.\d+\.\d+$/.test(version ?? '') || (flag && flag !== '--submit')) throw new Error('Usage: bun scripts/app-store-submit.ts <version> [--submit]')

function api(method: string, path: string, data?: object) {
  const output = execFileSync(process.execPath, [join(import.meta.dirname, 'asc-api.ts'), method, path, ...(data ? [JSON.stringify({ data })] : [])], { encoding: 'utf8' })
  const [status, ...lines] = output.split('\n')
  const body = lines.join('\n').trim()
  if (!/^2/.test(status)) throw new Error(`${method} ${path}: ${status} ${body.slice(0, 700)}`)
  return body.startsWith('{') ? JSON.parse(body) : undefined
}

const app = { data: { type: 'apps', id: APP } }
const [latest] = api('GET', `/v1/builds?filter[app]=${APP}&filter[preReleaseVersion.version]=${version}&filter[processingState]=VALID&filter[buildAudienceType]=APP_STORE_ELIGIBLE&sort=-uploadedDate&limit=1`).data
if (!latest) throw new Error(`No processed App Store build of ${version} yet`)
const build = { data: { type: 'builds', id: latest.id } }

const versions = api('GET', `/v1/apps/${APP}/appStoreVersions?filter[platform]=IOS&filter[versionString]=${version}`).data
const id: string = versions[0]?.id ?? api('POST', '/v1/appStoreVersions', {
  type: 'appStoreVersions',
  attributes: { platform: 'IOS', versionString: version, releaseType: 'AFTER_APPROVAL', copyright: `${new Date().getFullYear()} Tamagui LLC` },
  relationships: { app, build },
}).data.id
if (versions.length) api('PATCH', `/v1/appStoreVersions/${id}`, { type: 'appStoreVersions', id, relationships: { build } })

const whatsNew = readFileSync(join(import.meta.dirname, '../whats-new.txt'), 'utf8').trim()
for (const { id: locale } of api('GET', `/v1/appStoreVersions/${id}/appStoreVersionLocalizations`).data)
  api('PATCH', `/v1/appStoreVersionLocalizations/${locale}`, { type: 'appStoreVersionLocalizations', id: locale, attributes: { whatsNew } })

if (flag) {
  const open = api('GET', `/v1/reviewSubmissions?filter[app]=${APP}&filter[platform]=IOS&filter[state]=READY_FOR_REVIEW`).data[0]
  const submission: string = (open ?? api('POST', '/v1/reviewSubmissions', { type: 'reviewSubmissions', attributes: { platform: 'IOS' }, relationships: { app } }).data).id
  if (!open) api('POST', '/v1/reviewSubmissionItems', {
    type: 'reviewSubmissionItems',
    relationships: { reviewSubmission: { data: { type: 'reviewSubmissions', id: submission } }, appStoreVersion: { data: { type: 'appStoreVersions', id } } },
  })
  api('PATCH', `/v1/reviewSubmissions/${submission}`, { type: 'reviewSubmissions', id: submission, attributes: { submitted: true } })
}
console.log(`${version} build ${latest.attributes.version}: ${api('GET', `/v1/appStoreVersions/${id}`).data.attributes.appStoreState}`)
