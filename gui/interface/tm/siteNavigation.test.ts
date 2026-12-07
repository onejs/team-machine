import { displaySiteNavigationUrl } from './siteNavigation'

const failures: string[] = []

function assert(condition: unknown, message: string) {
  if (!condition) failures.push(message)
}

const siteUrl = 'http://localhost:8742'
const proxyUrl = 'http://127.0.0.1:7777/api/sites/site-ab-x-8742/proxy/?token=daemon-token'

assert(
  displaySiteNavigationUrl('http://localhost:8742/page2', siteUrl) === 'http://localhost:8742/page2',
  'raw site navigation URL should display as-is'
)
assert(
  displaySiteNavigationUrl(proxyUrl, siteUrl, proxyUrl) === siteUrl,
  'proxy root should display the canonical site URL, not daemon proxy URL'
)
assert(
  displaySiteNavigationUrl(
    'http://127.0.0.1:7777/api/sites/site-ab-x-8742/proxy/page2?token=daemon-token',
    siteUrl,
    proxyUrl
  ) === 'http://localhost:8742/page2',
  'proxy page navigation should map to the canonical site path and drop daemon token'
)
assert(
  displaySiteNavigationUrl(
    'http://127.0.0.1:7777/api/sites/site-ab-x-8742/proxy/docs/a?x=1&token=daemon-token#top',
    siteUrl,
    proxyUrl
  ) === 'http://localhost:8742/docs/a?x=1#top',
  'proxy nested navigation should preserve non-token query and hash'
)

if (failures.length) {
  console.error(`SITE_NAVIGATION_FAIL ${failures.join('; ')}`)
  process.exit(1)
}

console.log('siteNavigation.test passed')
