
import { modelDisplayLabel } from '~/features/tm/spawnModel'

// vendor logo path data + the inline-SVG string helper, renderer-free on purpose:
// The bun-run conformance gates must not pull react-native-svg because its import
// chain reaches raw react-native Flow files that bun cannot parse. React
// components live in modelLogos.tsx.
//
// path data is vendored single-path 24x24 SVGs from simple-icons (CC0); claude is
// the hand-drawn asterisk mark (simple-icons `claude`, brand #D97757) — NOT the
// angular Anthropic "A" wordmark; openai predates its trademark-removal from
// current simple-icons, so it's pinned from simple-icons@11.14.0.

export const CLAUDE_PATH =
  'm4.7144 15.9555 4.7174-2.6471.079-.2307-.079-.1275h-.2307l-.7893-.0486-2.6956-.0729-2.3375-.0971-2.2646-.1214-.5707-.1215-.5343-.7042.0546-.3522.4797-.3218.686.0608 1.5179.1032 2.2767.1578 1.6514.0972 2.4468.255h.3886l.0546-.1579-.1336-.0971-.1032-.0972L6.973 9.8356l-2.55-1.6879-1.3356-.9714-.7225-.4918-.3643-.4614-.1578-1.0078.6557-.7225.8803.0607.2246.0607.8925.686 1.9064 1.4754 2.4893 1.8336.3643.3035.1457-.1032.0182-.0728-.164-.2733-1.3539-2.4467-1.445-2.4893-.6435-1.032-.17-.6194c-.0607-.255-.1032-.4674-.1032-.7285L6.287.1335 6.6997 0l.9957.1336.419.3642.6192 1.4147 1.0018 2.2282 1.5543 3.0296.4553.8985.2429.8318.091.255h.1579v-.1457l.1275-1.706.2368-2.0947.2307-2.6957.0789-.7589.3764-.9107.7468-.4918.5828.2793.4797.686-.0668.4433-.2853 1.8517-.5586 2.9021-.3643 1.9429h.2125l.2429-.2429.9835-1.3053 1.6514-2.0643.7286-.8196.85-.9046.5464-.4311h1.0321l.759 1.1293-.34 1.1657-1.0625 1.3478-.8804 1.1414-1.2628 1.7-.7893 1.36.0729.1093.1882-.0183 2.8535-.607 1.5421-.2794 1.8396-.3157.8318.3886.091.3946-.3278.8075-1.967.4857-2.3072.4614-3.4364.8136-.0425.0304.0486.0607 1.5482.1457.6618.0364h1.621l3.0175.2247.7892.522.4736.6376-.079.4857-1.2142.6193-1.6393-.3886-3.825-.9107-1.3113-.3279h-.1822v.1093l1.0929 1.0686 2.0035 1.8092 2.5075 2.3314.1275.5768-.3218.4554-.34-.0486-2.2039-1.6575-.85-.7468-1.9246-1.621h-.1275v.17l.4432.6496 2.3436 3.5214.1214 1.0807-.17.3521-.6071.2125-.6679-.1214-1.3721-1.9246L14.38 17.959l-1.1414-1.9428-.1397.079-.674 7.2552-.3156.3703-.7286.2793-.6071-.4614-.3218-.7468.3218-1.4753.3886-1.9246.3157-1.53.2853-1.9004.17-.6314-.0121-.0425-.1397.0182-1.4328 1.9672-2.1796 2.9446-1.7243 1.8456-.4128.164-.7164-.3704.0667-.6618.4008-.5889 2.386-3.0357 1.4389-1.882.929-1.0868-.0062-.1579h-.0546l-6.3385 4.1164-1.1293.1457-.4857-.4554.0608-.7467.2307-.2429 1.9064-1.3114Z'

export const OPENAI_PATH =
  'M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z'

// official DeepSeek whale mark from simple-icons (CC0), normalized to 24x24.
export const DEEPSEEK_PATH =
  'M23.748 4.651c-.254-.124-.364.113-.512.233-.051.04-.094.09-.137.137-.372.397-.806.657-1.373.626-.829-.046-1.537.214-2.163.848-.133-.782-.575-1.248-1.247-1.548-.352-.155-.708-.311-.955-.65-.172-.24-.219-.509-.305-.774-.055-.16-.11-.323-.293-.35-.2-.031-.278.136-.356.276-.313.572-.434 1.202-.422 1.84.027 1.436.633 2.58 1.838 3.393.137.094.172.187.129.323-.082.28-.18.553-.266.833-.055.179-.137.218-.328.14a5.5 5.5 0 0 1-1.737-1.179c-.857-.828-1.631-1.743-2.597-2.46a12 12 0 0 0-.689-.47c-.985-.957.13-1.743.387-1.836.27-.098.094-.433-.778-.428-.872.003-1.67.295-2.687.685a3 3 0 0 1-.465.136 9.6 9.6 0 0 0-2.883-.101c-1.885.21-3.39 1.1-4.497 2.622C.082 8.776-.231 10.854.152 13.02c.403 2.284 1.568 4.175 3.36 5.653 1.857 1.533 3.997 2.284 6.438 2.14 1.482-.085 3.132-.284 4.994-1.86.47.234.962.328 1.78.398.629.058 1.235-.031 1.705-.129.735-.155.684-.836.418-.961-2.155-1.004-1.682-.595-2.112-.926 1.095-1.295 2.768-3.598 3.284-6.733.05-.346.115-.834.108-1.114-.004-.171.035-.238.23-.257a4.2 4.2 0 0 0 1.545-.475c1.397-.763 1.96-2.016 2.093-3.517.02-.23-.004-.467-.247-.588M11.58 18.168c-2.088-1.642-3.101-2.183-3.52-2.16-.39.024-.32.472-.234.763.09.288.207.487.371.74.114.167.192.416-.113.603-.673.416-1.842-.14-1.897-.168-1.361-.801-2.5-1.86-3.301-3.306-.775-1.393-1.225-2.888-1.299-4.482-.02-.385.094-.522.477-.592a4.7 4.7 0 0 1 1.53-.038c2.131.311 3.946 1.264 5.467 2.774.868.86 1.525 1.887 2.202 2.89.72 1.066 1.494 2.082 2.48 2.915.348.291.626.513.892.677-.802.09-2.14.109-3.055-.615zm1.001-6.44a.306.306 0 0 1 .415-.287.3.3 0 0 1 .113.074.3.3 0 0 1 .086.214c0 .17-.136.307-.308.307a.303.303 0 0 1-.306-.307m3.11 1.596c-.2.081-.4.151-.591.16a1.25 1.25 0 0 1-.798-.254c-.274-.23-.47-.358-.551-.758a1.7 1.7 0 0 1 .015-.588c.07-.327-.007-.537-.238-.727-.188-.156-.426-.199-.689-.199a.6.6 0 0 1-.254-.078.253.253 0 0 1-.114-.358 1 1 0 0 1 .192-.21c.356-.202.767-.136 1.146.016.352.144.618.408 1.001.782.392.451.462.576.685.915.176.264.336.536.446.848.066.194-.02.353-.25.45'

// official Google Gemini sparkle mark (also used for Google Antigravity / AGY).
export const GEMINI_PATH =
  'M11.04 19.32Q12 21.51 12 24q0-2.49.93-4.68.96-2.19 2.58-3.81t3.81-2.55Q21.51 12 24 12q-2.49 0-4.68-.93a12.3 12.3 0 0 1-3.81-2.58 12.3 12.3 0 0 1-2.58-3.81Q12 2.49 12 0q0 2.49-.96 4.68-.93 2.19-2.55 3.81a12.3 12.3 0 0 1-3.81 2.58Q2.49 12 0 12q2.49 0 4.68.96 2.19.93 3.81 2.55t2.55 3.81'

// official OpenCode mark from anomalyco/opencode's provider icon set.
export const OPENCODE_PATH =
  'M8.40005 17.4H19.2001V21H4.80005V13.8H8.40005V17.4ZM15.6001 10.2V13.8H8.40005V10.2H15.6001ZM19.2001 10.2H15.6001V6.6H4.80005V3H19.2001V10.2Z'

// official pi.dev mark, normalized from its native 800x800 viewbox so every
// renderer can use the shared 24x24 harness-logo path.
export const PI_PATH =
  'M4.9587 4.9587H15.5208V12H12V15.5208H8.4795V19.0416H4.9587ZM8.4795 8.4795V12H12V8.4795ZM15.5208 12H19.0416V19.0416H15.5208Z'

// official Grok / xAI stylized mark, normalized to 24x24.
export const GROK_PATH =
  'M18.244 2.25h3.308l-7.227 8.26 8.502 11.24H16.17l-5.214-6.817L4.99 21.75H1.68l7.73-8.835L1.254 2.25H8.08l4.713 6.231zm-1.161 17.52h1.833L7.084 4.126H5.117z'

// official xAI company mark, normalized to 24x24.
export const XAI_PATH =
  'M6.469 8.776L16.512 23h-4.464L2.005 8.776H6.47zm-.004 7.9l2.233 3.164L6.467 23H2l4.465-6.324zM22 2.582V23h-3.659V7.764L22 2.582zM22 1l-9.952 14.095-2.233-3.163L17.533 1H22z'

// official Meta infinity loop mark from simple-icons (CC0), normalized to 24x24.
export const META_PATH =
  'M6.915 4.03c-1.968 0-3.683 1.28-4.871 3.113C.704 9.208 0 11.883 0 14.449c0 .706.07 1.369.21 1.973a6.624 6.624 0 0 0 .265.86 5.297 5.297 0 0 0 .371.761c.696 1.159 1.818 1.927 3.593 1.927 1.497 0 2.633-.671 3.965-2.444.76-1.012 1.144-1.626 2.663-4.32l.756-1.339.186-.325c.061.1.121.196.183.3l2.152 3.595c.724 1.21 1.665 2.556 2.47 3.314 1.046.987 1.992 1.22 3.06 1.22 1.075 0 1.876-.355 2.455-.843a3.743 3.743 0 0 0 .81-.973c.542-.939.861-2.127.861-3.745 0-2.72-.681-5.357-2.084-7.45-1.282-1.912-2.957-2.93-4.716-2.93-1.047 0-2.088.467-3.053 1.308-.652.57-1.257 1.29-1.82 2.05-.69-.875-1.335-1.547-1.958-2.056-1.182-.966-2.315-1.303-3.454-1.303zm10.16 2.053c1.147 0 2.188.758 2.992 1.999 1.132 1.748 1.647 4.195 1.647 6.4 0 1.548-.368 2.9-1.839 2.9-.58 0-1.027-.23-1.664-1.004-.496-.601-1.343-1.878-2.832-4.358l-.617-1.028a44.908 44.908 0 0 0-1.255-1.98c.07-.109.141-.224.211-.327 1.12-1.667 2.118-2.602 3.358-2.602zm-10.201.553c1.265 0 2.058.791 2.675 1.446.307.327.737.871 1.234 1.579l-1.02 1.566c-.757 1.163-1.882 3.017-2.837 4.338-1.191 1.649-1.81 1.817-2.486 1.817-.524 0-1.038-.237-1.383-.794-.263-.426-.464-1.13-.464-2.046 0-2.221.63-4.535 1.66-6.088.454-.687.964-1.226 1.533-1.533a2.264 2.264 0 0 1 1.088-.285z'

// official Mistral mark, normalized to 24x24.
export const MISTRAL_PATH =
  'M3.428 3.4h3.429v3.428h3.429v3.429h-.002 3.431V6.828h3.427V3.4h3.43v13.714H24v3.429H13.714v-3.428h-3.428v-3.429h-3.43v3.428h3.43v3.429H0v-3.429h3.428V3.4zm10.286 13.715h3.428v-3.429h-3.427v3.429z'

// harness is a free daemon string (the row column is `string`); the logo/brand
// switches all default-case unknowns, so accept any string, not just the known union.
export type Harness = string | undefined

export type HarnessBrand = {
  tile: `#${string}`
  mark: `#${string}`
  bare: `#${string}` | null
}

// Curated high-contrast palette for deterministic fallback colors
export const HARNESS_FALLBACK_PALETTE: readonly `#${string}`[] = [
  '#2563EB', // Royal Blue
  '#7C3AED', // Violet
  '#DB2777', // Pink
  '#D97706', // Amber
  '#059669', // Emerald
  '#0891B2', // Cyan
  '#EA580C', // Orange
  '#4F46E5', // Indigo
  '#0D9488', // Teal
  '#E11D48', // Rose
  '#65A30D', // Lime
  '#9333EA', // Purple
  '#0284C7', // Sky
  '#C026D3', // Fuchsia
  '#16A34A', // Green
  '#CA8A04', // Yellow-gold
] as const

function harnessHash(seed: string): number {
  let hash = 0
  for (let i = 0; i < seed.length; i++) {
    hash = (hash * 31 + seed.charCodeAt(i)) >>> 0
  }
  return hash
}

export function fallbackHarnessColor(harness: string): `#${string}` {
  const hash = harnessHash(harness.trim().toLowerCase())
  return HARNESS_FALLBACK_PALETTE[hash % HARNESS_FALLBACK_PALETTE.length]
}

// Derives a clean 1-2 character uppercase abbreviation for badge fallbacks
export function harnessInitials(harness: Harness): string {
  if (!harness?.trim()) return 'B'
  let raw = harness.trim()
  // Remove namespace prefix if present (e.g., "global:runner" -> "runner")
  if (raw.includes(':')) {
    raw = raw.slice(raw.lastIndexOf(':') + 1)
  }
  raw = raw.replace(/^(runner|agent|harness)[-_]/i, '').trim()
  if (!raw) return 'B'

  const parts = raw.split(/[-_\s]+/).filter(Boolean)
  if (parts.length >= 2) {
    const first = parts[0].charAt(0).toUpperCase()
    const second = parts[1].charAt(0).toUpperCase()
    return `${first}${second}`
  }

  // Single word:
  const letters = raw.replace(/[^a-zA-Z0-9]/g, '')
  if (letters.length <= 2) {
    return letters.toUpperCase() || 'B'
  }
  return letters.slice(0, 2).toUpperCase()
}

export function harnessLogoPath(harness: Harness): string {
  if (!harness) return ''
  const key = harness.trim().toLowerCase()
  switch (key) {
    case 'claude':
    case 'anthropic':
      return CLAUDE_PATH
    case 'codex':
    case 'openai':
    case 'chatgpt':
      return OPENAI_PATH
    case 'deepseek':
      return DEEPSEEK_PATH
    case 'gemini':
    case 'agy':
    case 'antigravity':
    case 'google':
      return GEMINI_PATH
    case 'opencode':
    case 'open-code':
      return OPENCODE_PATH
    case 'pi':
    case 'inflection':
      return PI_PATH
    case 'xai':
      return XAI_PATH
    case 'grok':
      return GROK_PATH
    case 'meta':
    case 'llama':
    case 'muse':
      return META_PATH
    case 'mistral':
      return MISTRAL_PATH
    default: {
      if (key.includes('gemini') || key.includes('agy') || key.includes('antigravity')) {
        return GEMINI_PATH
      }
      if (key.includes('claude') || key.includes('anthropic')) {
        return CLAUDE_PATH
      }
      if (key.includes('codex') || key.includes('openai')) {
        return OPENAI_PATH
      }
      if (key.includes('deepseek')) {
        return DEEPSEEK_PATH
      }
      if (key.includes('xai')) {
        return XAI_PATH
      }
      if (key.includes('grok')) {
        return GROK_PATH
      }
      if (key.includes('meta') || key.includes('llama') || key.includes('muse')) {
        return META_PATH
      }
      if (key.includes('mistral')) {
        return MISTRAL_PATH
      }
      return ''
    }
  }
}

// bare marks use the surface text color when the provider has no bare color.
export function harnessBrand(harness: Harness): HarnessBrand | null {
  if (!harness?.trim()) return null
  const key = harness.trim().toLowerCase()

  // 1. Direct known provider/harness mapping
  switch (key) {
    case 'claude':
    case 'anthropic':
      return { tile: '#D97757', mark: '#FFF7ED', bare: '#D97757' }
    case 'codex':
    case 'openai':
    case 'chatgpt':
      return { tile: '#000000', mark: '#FFFFFF', bare: null }
    case 'gemini':
    case 'agy':
    case 'antigravity':
    case 'google':
      return { tile: '#4285F4', mark: '#FFFFFF', bare: '#4285F4' }
    case 'deepseek':
      return { tile: '#0066FF', mark: '#FFFFFF', bare: '#0066FF' }
    case 'opencode':
    case 'open-code':
      return { tile: '#1E1E1E', mark: '#FFFFFF', bare: null }
    case 'pi':
    case 'inflection':
      return { tile: '#2563EB', mark: '#FFFFFF', bare: '#2563EB' }
    case 'grok':
    case 'xai':
      return { tile: '#000000', mark: '#FFFFFF', bare: null }
    case 'meta':
    case 'llama':
    case 'muse':
      return { tile: '#0081FB', mark: '#FFFFFF', bare: '#0081FB' }
    case 'mistral':
      return { tile: '#FF7000', mark: '#FFFFFF', bare: '#FF7000' }
    case 'cohere':
      return { tile: '#39594D', mark: '#FFFFFF', bare: '#39594D' }
    case 'qwen':
    case 'alibaba':
      return { tile: '#615CED', mark: '#FFFFFF', bare: '#615CED' }
    case 'bedrock':
    case 'amazon':
    case 'aws':
      return { tile: '#FF9900', mark: '#FFFFFF', bare: '#FF9900' }
    case 'azure':
    case 'microsoft':
      return { tile: '#0078D4', mark: '#FFFFFF', bare: '#0078D4' }
    case 'nvidia':
      return { tile: '#76B900', mark: '#FFFFFF', bare: '#76B900' }
    case 'perplexity':
      return { tile: '#1FB8CD', mark: '#FFFFFF', bare: '#1FB8CD' }
    case 'ollama':
      return { tile: '#1E1E1E', mark: '#FFFFFF', bare: null }
    case 'shell':
    case 'terminal':
      return { tile: '#1E1E1E', mark: '#FFFFFF', bare: null }
  }

  // 2. Keyword substring matching for custom runner strings (e.g., "google-runner", "my-claude-agent")
  if (key.includes('gemini') || key.includes('agy') || key.includes('antigravity') || key.includes('google')) {
    return { tile: '#4285F4', mark: '#FFFFFF', bare: '#4285F4' }
  }
  if (key.includes('claude') || key.includes('anthropic')) {
    return { tile: '#D97757', mark: '#FFF7ED', bare: '#D97757' }
  }
  if (key.includes('codex') || key.includes('openai') || key.includes('chatgpt')) {
    return { tile: '#000000', mark: '#FFFFFF', bare: null }
  }
  if (key.includes('deepseek')) {
    return { tile: '#0066FF', mark: '#FFFFFF', bare: '#0066FF' }
  }
  if (key.includes('llama') || key.includes('meta') || key.includes('muse')) {
    return { tile: '#0081FB', mark: '#FFFFFF', bare: '#0081FB' }
  }
  if (key.includes('mistral')) {
    return { tile: '#FF7000', mark: '#FFFFFF', bare: '#FF7000' }
  }
  if (key.includes('grok') || key.includes('xai')) {
    return { tile: '#000000', mark: '#FFFFFF', bare: null }
  }
  if (key.includes('qwen') || key.includes('alibaba')) {
    return { tile: '#615CED', mark: '#FFFFFF', bare: '#615CED' }
  }
  if (key.includes('cohere')) {
    return { tile: '#39594D', mark: '#FFFFFF', bare: '#39594D' }
  }
  if (key.includes('bedrock') || key.includes('amazon') || key.includes('aws')) {
    return { tile: '#FF9900', mark: '#FFFFFF', bare: '#FF9900' }
  }
  if (key.includes('azure') || key.includes('microsoft')) {
    return { tile: '#0078D4', mark: '#FFFFFF', bare: '#0078D4' }
  }
  if (key.includes('nvidia')) {
    return { tile: '#76B900', mark: '#FFFFFF', bare: '#76B900' }
  }
  if (key.includes('perplexity')) {
    return { tile: '#1FB8CD', mark: '#FFFFFF', bare: '#1FB8CD' }
  }

  // 3. Deterministic hash fallback for arbitrary custom runner/model names
  const color = fallbackHarnessColor(key)
  return {
    tile: color,
    mark: '#FFFFFF',
    bare: color,
  }
}

// inline-SVG markup for the stage WebView avatars (an HTML string, not a React
// tree). `color` is a CSS color (e.g. 'currentColor' / a var()) so it inherits
// the avatar's themed text color. Known harnesses get their mark; custom harnesses
// render a crisp typographic initials badge in the SVG viewBox.
export function harnessLogoSvg(harness: Harness, color: string, size: number): string {
  const path = harnessLogoPath(harness)
  if (path) {
    return `<svg width="${size}" height="${size}" viewBox="0 0 24 24" fill="${color}" aria-hidden="true"><path d="${path}" fill="${color}" /></svg>`
  }
  const initials = harnessInitials(harness)
  const fontSize = initials.length > 1 ? 11 : 13
  return `<svg width="${size}" height="${size}" viewBox="0 0 24 24" aria-hidden="true"><text x="12" y="16.5" text-anchor="middle" font-family="system-ui, -apple-system, sans-serif" font-size="${fontSize}" font-weight="800" fill="${color}">${initials}</text></svg>`
}

export interface OverviewModelCompany {
  id: string
  name: string
  count: number
}

export type OverviewSessionModel = OverviewModelCompany

export type BackendIdentitySession = {
  harness?: string | null
  model?: string | null
  runner?: string | null
  runner_schema?: {
    presentation?: {
      provider?: string | null
    } | null
  } | null
  launch_receipt?: {
    provider_id?: string | null
    model?: string | null
  } | null
} | null | undefined

// True backend provider for a session, resolved from runner metadata rather
// than harness branding. The launch receipt's provider_id is authoritative
// (it freezes the resolved presentation provider at launch), the runner
// schema carries the same presentation for live rows, and the harness is the
// fallback for rows with no configured runner. A Muse session launched
// through the `claude` harness reports `meta` here while `harness` stays
// `claude`; genuine Anthropic Claude keeps resolving to `claude`.
export function backendProvider(session: BackendIdentitySession): string {
  const receipt = session?.launch_receipt?.provider_id?.trim()
  if (receipt) return receipt.toLowerCase()
  const presented = session?.runner_schema?.presentation?.provider?.trim()
  if (presented) return presented.toLowerCase()
  return (session?.harness ?? '').trim().toLowerCase()
}

// True backend model for a session. The live model is already the effective
// serving model, so it is preferred; the receipt's frozen runner option is
// the fallback before a runtime model has resolved.
export function backendModel(session: BackendIdentitySession): string | undefined {
  const model = session?.model?.trim()
  if (model) return model
  return session?.launch_receipt?.model?.trim() || undefined
}

// Maps a session's backend/model/runner to its parent company/provider brand.
// Backend-first: a Claude-harness session serving a third-party backend
// belongs to its backend's company, so the harness check must never
// short-circuit before the backend, model, and runner signals are read.
export function sessionCompany(session?: {
  harness?: string | null
  model?: string | null
  runner?: string | null
  runner_schema?: {
    presentation?: {
      provider?: string | null
    } | null
  } | null
  launch_receipt?: {
    provider_id?: string | null
    model?: string | null
  } | null
} | null): string {
  if (!session) return 'Other'
  const backend = backendProvider(session)
  const harness = (session.harness ?? '').toLowerCase().trim()
  const model = (session.model ?? '').toLowerCase().trim()
  const runner = (session.runner ?? '').toLowerCase().trim()

  if (
    backend === 'deepseek' ||
    model.includes('deepseek') ||
    runner.includes('deepseek')
  ) {
    return 'DeepSeek'
  }
  if (
    backend === 'meta' ||
    backend === 'llama' ||
    harness === 'llama' ||
    harness === 'meta' ||
    model.includes('llama') ||
    model.includes('muse') ||
    runner.includes('llama') ||
    runner.includes('meta') ||
    runner.includes('muse')
  ) {
    return 'Muse'
  }
  if (
    harness === 'claude' ||
    harness === 'anthropic' ||
    backend === 'claude' ||
    backend === 'anthropic' ||
    model.includes('claude') ||
    model.includes('sonnet') ||
    model.includes('opus') ||
    model.includes('haiku') ||
    runner.includes('claude') ||
    runner.includes('anthropic')
  ) {
    return 'Anthropic'
  }
  if (
    harness === 'codex' ||
    harness === 'openai' ||
    harness === 'chatgpt' ||
    model.includes('gpt') ||
    model.includes('o1') ||
    model.includes('o3') ||
    model.includes('o4') ||
    runner.includes('codex') ||
    runner.includes('openai')
  ) {
    return 'OpenAI'
  }
  if (
    harness === 'gemini' ||
    harness === 'google' ||
    harness === 'agy' ||
    harness === 'antigravity' ||
    model.includes('gemini') ||
    runner.includes('gemini') ||
    runner.includes('agy') ||
    runner.includes('antigravity')
  ) {
    return 'Google'
  }
  if (
    harness === 'grok' ||
    harness === 'xai' ||
    model.includes('grok') ||
    runner.includes('grok') ||
    runner.includes('xai')
  ) {
    return 'xAI'
  }
  if (harness === 'mistral' || model.includes('mistral') || runner.includes('mistral')) {
    return 'Mistral'
  }
  if (harness === 'qwen' || harness === 'alibaba' || model.includes('qwen') || runner.includes('qwen')) {
    return 'Alibaba'
  }
  if (harness === 'pi' || harness === 'inflection' || model.includes('pi')) {
    return 'Inflection'
  }
  if (harness === 'opencode' || harness === 'open-code') {
    return 'OpenCode'
  }
  return 'Other'
}

// Groups sessions by company and counts active sessions per company
export function overviewModelCompanies<T extends { session?: any }>(
  cards: readonly T[]
): OverviewModelCompany[] {
  const counts = new Map<string, number>()
  for (const card of cards) {
    const company = sessionCompany(card.session)
    counts.set(company, (counts.get(company) ?? 0) + 1)
  }
  return Array.from(counts.entries())
    .map(([id, count]) => ({ id, name: id, count }))
    .sort((a, b) => b.count - a.count || a.name.localeCompare(b.name))
}

// Maps a session's model to a canonical display name
export function sessionModel(session?: {
  model?: string | null
  runner_options?: Record<string, any> | null
} | null): string {
  if (!session) return 'Other'
  const raw = (session.model ?? session.runner_options?.model ?? '').trim()
  if (!raw) return 'Other'
  const label = modelDisplayLabel(raw)
  return label === 'Default' ? 'Other' : label
}

// Groups sessions by model and counts active sessions per model
export function overviewSessionModels<T extends { session?: any }>(
  cards: readonly T[]
): OverviewSessionModel[] {
  const counts = new Map<string, number>()
  for (const card of cards) {
    const model = sessionModel(card.session)
    counts.set(model, (counts.get(model) ?? 0) + 1)
  }
  return Array.from(counts.entries())
    .map(([id, count]) => ({ id, name: id, count }))
    .sort((a, b) => b.count - a.count || a.name.localeCompare(b.name))
}

