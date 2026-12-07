import { defineRule } from 'team-machine'
type Protocol = 'anthropic' | 'gemini' | 'open_ai' | 'ollama'

type Route = {
  protocol: Protocol
  endpoint: string
  key_names: string[]
  endpoint_environment?: string
  model_prefix?: string
  disable_thinking?: boolean
}

const route = (endpoint: string, key?: string, protocol: Protocol = 'open_ai'): Route => ({
  protocol, endpoint, key_names: key ? [key] : [],
})

const gemini = route('https://generativelanguage.googleapis.com/v1beta', 'GEMINI_API_KEY', 'gemini')
const xai = route('https://api.x.ai/v1', 'XAI_API_KEY')
const openrouter = route('https://openrouter.ai/api/v1', 'OPEN_ROUTER_API_KEY')

const routes: Record<string, Route> = {
  anthropic: {
    ...route('https://api.anthropic.com/v1', 'ANTHROPIC_API_KEY', 'anthropic'),
    key_names: ['ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN'],
    endpoint_environment: 'ANTHROPIC_BASE_URL',
  },
  gemini,
  google: gemini,
  openai: {
    ...route('https://api.openai.com/v1', 'OPENAI_API_KEY'),
    endpoint_environment: 'OPENAI_BASE_URL',
  },
  deepseek: {
    ...route('https://api.deepseek.com/v1', 'DEEPSEEK_API_KEY'),
    disable_thinking: true,
  },
  xai,
  grok: xai,
  groq: route('https://api.groq.com/openai/v1', 'GROQ_API_KEY'),
  openrouter,
  open_router: openrouter,
  fireworks: {
    ...route('https://api.fireworks.ai/inference/v1', 'FIREWORKS_API_KEY'),
    model_prefix: 'accounts/fireworks/models/',
  },
  together: route('https://api.together.xyz/v1', 'TOGETHER_API_KEY'),
  aihubmix: route('https://aihubmix.com/v1', 'AIHUBMIX_API_KEY'),
  mimo: route('https://api.xiaomimimo.com/v1', 'MIMO_API_KEY'),
  moonshot: route('https://api.moonshot.cn/v1', 'MOONSHOT_API_KEY'),
  nebius: route('https://api.studio.nebius.ai/v1', 'NEBIUS_API_KEY'),
  zai: route('https://api.z.ai/api/paas/v4', 'ZAI_API_KEY'),
  bigmodel: route('https://open.bigmodel.cn/api/paas/v4', 'BIGMODEL_API_KEY'),
  aliyun: route('https://dashscope.aliyuncs.com/compatible-mode/v1', 'ALIYUN_API_KEY'),
  baidu: route('https://qianfan.baidubce.com/v2', 'BAIDU_API_KEY'),
  github_copilot: route('https://models.github.ai/inference', 'GITHUB_TOKEN'),
  minimax: route('https://api.minimax.io/anthropic/v1', 'MINIMAX_API_KEY', 'anthropic'),
  ollama_cloud: route('https://ollama.com', 'OLLAMA_API_KEY', 'ollama'),
  ollama: route('http://localhost:11434', undefined, 'ollama'),
}

export function resolveResumeProvider(provider: string): Route | null {
  if (!Object.hasOwn(routes, provider)) return null
  return routes[provider] ?? null
}

export default defineRule<'resume-provider'>((_ctx, request) => resolveResumeProvider(request as string))
