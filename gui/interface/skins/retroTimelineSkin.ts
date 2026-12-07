import { defineSkin, type SkinStyle } from 'one/skin'
import { encodeSkinSound, SKIN_SAMPLE_RATE } from './skinAudio'

import {
  RETRO_BAR,
  RETRO_BAR_TEXT,
  RETRO_GROUND,
  RETRO_INPUT,
  RETRO_INPUT_TEXT,
  RETRO_LINK,
  RETRO_SETTINGS_ACCENT,
  RETRO_SETTINGS_DIVIDER,
  RETRO_SETTINGS_GROUND,
  RETRO_SETTINGS_TITLE,
  RETRO_TAB_ACTIVE,
  RETRO_TAB_IDLE,
} from './skinTokens'
export {
  RETRO_BAR,
  RETRO_BAR_TEXT,
  RETRO_GROUND,
  RETRO_INPUT,
  RETRO_INPUT_TEXT,
  RETRO_LINK,
  RETRO_SETTINGS_ACCENT,
  RETRO_SETTINGS_DIVIDER,
  RETRO_SETTINGS_GROUND,
  RETRO_SETTINGS_TITLE,
  RETRO_TAB_ACTIVE,
  RETRO_TAB_IDLE,
}
const RETRO_BLUE = '#237ac4'
const RETRO_SLATE = '#3e4e60'

const INK = { default: '#141e28', dark: '#f0f4f9' }
const QUIET = { default: '#5b6774', dark: '#aebdcb' }
const RULE = { default: '#cdd4dc', dark: '#394552' }
const BAR: SkinStyle = {
  backgroundColor: RETRO_BAR,
  backgroundImage: 'linear-gradient(180deg, #596676 0%, #3f4a59 48%, #35404e 51%, #26303b 100%)',
  borderTopWidth: 0.5,
  borderTopColor: '#929daa',
  borderBottomWidth: 1,
  borderBottomColor: '#151b23',
  color: RETRO_BAR_TEXT,
}
const BUTTON: SkinStyle = {
  backgroundColor: '#394552',
  backgroundImage: 'linear-gradient(180deg, #667587 0%, #505d6c 48%, #414e5e 51%, #343e4a 100%)',
  borderRadius: 5,
  borderWidth: 1,
  borderColor: '#18202a',
  boxShadow: 'inset 0 1px 0 rgba(255,255,255,0.24), 0 1px 0 rgba(255,255,255,0.12)',
  color: RETRO_BAR_TEXT,
  opacity: { active: 0.73 },
}
const BLUE_BUTTON: SkinStyle = {
  ...BUTTON,
  backgroundColor: RETRO_BLUE,
  backgroundImage: 'linear-gradient(180deg, #78b7ed 0%, #4998dd 47%, #297fc7 51%, #1b5f9f 100%)',
  borderColor: '#173958',
}

const LINEN = `
fn shade(uv: vec2f) -> vec4f {
  let px = uv * uniforms.resolution;
  let weave = sin(px.x * 1.39) * 0.009 + sin(px.y * 1.79) * 0.008;
  let threads = sin(px.x * 0.29 + sin(px.y * 0.1)) * sin(px.y * 0.41) * 0.009;
  let grain = fract(sin(dot(floor(px), vec2f(12.9898, 78.233))) * 43758.5453) * 0.014;
  let light = weave + threads + grain - 0.027 * uv.y;
  return vec4f(vec3f(0.134, 0.165, 0.203) + vec3f(light), 1.0);
}
`

const RETRO_PINSTRIPE_WGSL = `
fn shade(uv: vec2f) -> vec4f {
  let dark = clamp(uniforms.dark, 0.0, 1.0);
  let px = uv * uniforms.resolution;
  let stripe = step(4.0, px.x - floor(px.x / 7.0) * 7.0);
  let lightA = vec3f(0.804, 0.827, 0.855);
  let lightB = vec3f(0.773, 0.800, 0.831);
  let darkA = vec3f(0.137, 0.173, 0.220);
  let darkB = vec3f(0.118, 0.149, 0.192);
  let col = mix(mix(lightA, lightB, stripe), mix(darkA, darkB, stripe), dark);
  let grad = (0.5 - uv.y) * mix(0.022, 0.016, dark);
  return vec4f(clamp(col + vec3f(grad), vec3f(0.0), vec3f(1.0)), 1.0);
}
`

function refreshSound(finished: boolean) {
  const length = Math.round(SKIN_SAMPLE_RATE * (finished ? 0.18 : 0.10))
  const samples = new Float32Array(length)
  for (let index = 0; index < length; index++) {
    const time = index / SKIN_SAMPLE_RATE
    const attack = Math.min(1, time / 0.002)
    const tail = Math.min(1, (length - index) / 64)
    const tickTime = Math.max(0, time - 0.022)
    const signal = finished
      ? 0.85 * Math.sin(2 * Math.PI * (690 - time * 1850) * time) * Math.exp(-time * 44)
        + 0.15 * Math.sin(2 * Math.PI * 1300 * time) * Math.exp(-time * 150)
      : 0.62 * Math.sin(2 * Math.PI * 1280 * time) * Math.exp(-time * 210)
        + 0.46 * Math.sin(2 * Math.PI * (1050 - 2200 * tickTime) * tickTime) * Math.exp(-tickTime * 95)
    samples[index] = signal * attack * tail
  }
  return encodeSkinSound(samples)
}

export const retroTimelineSkin = defineSkin({
  name: 'retro-timeline',
  controls: 'native',
  sounds: {
    refreshArmed: { src: refreshSound(false), volume: 0.24 },
    refreshSettled: { src: refreshSound(true), volume: 0.30 },
  },
  parts: {
    'app.ground': { style: { backgroundColor: { default: RETRO_GROUND.light, dark: RETRO_GROUND.dark } } },
    'retro.settings.ground': {
      style: {
        backgroundColor: { default: RETRO_SETTINGS_GROUND.light, dark: RETRO_SETTINGS_GROUND.dark },
        backgroundImage: {
          default: 'repeating-linear-gradient(90deg, #cdd3da 0px, #cdd3da 4px, #c5ccd4 4px, #c5ccd4 7px)',
          dark: 'repeating-linear-gradient(90deg, #232c38 0px, #232c38 4px, #1e2631 4px, #1e2631 7px)',
        },
        pointerEvents: 'none',
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: RETRO_PINSTRIPE_WGSL,
            uniforms: { dark: { state: 'dark' } },
          },
        },
      ],
    },
    'settings.section': {
      style: {
        borderRadius: 10,
        backgroundColor: { default: '#ffffff', dark: '#26313f' },
        borderWidth: 1,
        borderStyle: 'solid',
        borderColor: { default: '#a8b1bc', dark: '#141b23' },
        boxShadow: {
          default: 'inset 0 1px 0 rgba(255,255,255,0.9), 0 1px 0 rgba(255,255,255,0.75)',
          dark: 'inset 0 1px 0 rgba(255,255,255,0.12), 0 1px 0 rgba(0,0,0,0.4)',
        },
        overflow: 'hidden',
      },
    },
    'retro.bar': { style: BAR },
    'retro.bar.title': { style: { color: RETRO_BAR_TEXT, fontWeight: '700', fontSize: 18 } },
    'retro.bar.button': { style: BUTTON },
    'retro.bar.compose': { style: BLUE_BUTTON },
    'retro.tabs': {
      style: {
        backgroundColor: '#1a2029',
        backgroundImage: 'linear-gradient(180deg, #333d49 0%, #252c37 46%, #1a2028 49%, #161b23 100%)',
        borderTopColor: '#576474',
        borderTopWidth: 0.5,
        color: RETRO_BAR_TEXT,
      },
    },
    'retro.tabs.item': {
      style: {
        borderRadius: 4,
        backgroundColor: { default: 'transparent', selected: 'rgba(255,255,255,0.13)' },
        boxShadow: { default: 'none', selected: 'inset 0 1px 0 rgba(255,255,255,0.10)' },
      },
    },
    'retro.timeline.row': {
      style: {
        backgroundColor: { default: '#fbfcfd', dark: '#222c38', selected: '#dcecf9', 'dark:selected': '#2e4b67' },
        backgroundImage: {
          default: 'linear-gradient(180deg, #ffffff 0%, #f2f5f8 100%)',
          dark: 'linear-gradient(180deg, #25303d 0%, #1d2631 100%)',
          selected: 'none',
          'dark:selected': 'none',
          active: 'none',
        },
        borderBottomWidth: 0.5,
        borderBottomColor: RULE,
        color: INK,
      },
    },
    'retro.timeline.avatar': {
      style: {
        borderRadius: 7,
        borderWidth: 0.5,
        borderColor: '#182e4870',
        backgroundImage: 'linear-gradient(155deg, rgba(255,255,255,0.29), rgba(255,255,255,0) 46%, rgba(0,0,0,0.21))',
        boxShadow: 'inset 0 1px 0 rgba(255,255,255,0.24)',
        overflow: 'hidden',
      },
    },
    'retro.timeline.title': { style: { color: INK, fontWeight: '700' } },
    'retro.timeline.body': { style: { color: INK } },
    'retro.timeline.meta': { style: { color: QUIET } },
    'retro.timeline.group': {
      style: {
        backgroundColor: { default: '#cdd8e4', dark: '#334253' },
        backgroundImage: {
          default: 'linear-gradient(180deg, #f0f4f9 0%, #dce5ef 47%, #d5dfeb 50%, #c4d0dd 100%)',
          dark: 'linear-gradient(180deg, #445366 0%, #374659 47%, #323f51 50%, #293646 100%)',
        },
        borderTopWidth: 0.5,
        borderTopColor: { default: '#f9fbfe', dark: '#536377' },
        borderBottomWidth: 0.5,
        borderBottomColor: { default: '#a4b3c3', dark: '#202a36' },
      },
    },
    'retro.timeline.group.title': {
      style: {
        color: { default: RETRO_SLATE, dark: '#dae5f0' },
        fontWeight: '700',
      },
    },
    'retro.timeline.shelf': { style: { ...BUTTON, borderRadius: 0 } },
    'retro.refresh': {
      style: { backgroundColor: '#222a34' },
      layers: [{ slot: 'underlay', anchor: 'fill', shader: { source: LINEN } }],
      cues: [
        { on: { state: 'phase', equals: 'armed' }, sound: 'refreshArmed' },
        { on: { state: 'phase', equals: 'settled' }, sound: 'refreshSettled' },
      ],
    },
    'retro.refresh.orb': {
      style: {
        borderRadius: 16,
        borderWidth: 2,
        borderColor: '#111b28',
        backgroundColor: '#2576b5',
        backgroundImage: 'linear-gradient(145deg, #a6d5f7, #5499cf 40%, #1c65a2 66%, #175284)',
        boxShadow: 'inset 0 0 0 1px #89b9dc, 0 0 0 1px #475f76, 0 2px 5px #101722',
      },
    },
    'retro.refresh.ring': {
      style: {
        borderRadius: 10,
        borderWidth: 2,
        borderColor: '#0f4670',
        backgroundColor: '#377dab',
        backgroundImage: 'linear-gradient(145deg, #d0efff 0%, #79bedf 22%, #246aa0 52%, #205482 76%, #2b7eb4 100%)',
      },
    },
    'retro.card': {
      style: {
        backgroundColor: { default: '#fbfcfd', dark: '#25303d' },
        backgroundImage: {
          default: 'linear-gradient(180deg, #ffffff 0%, #f3f6f9 60%, #e7ecf2 100%)',
          dark: 'linear-gradient(180deg, #2f3b4a 0%, #25303d 60%, #1e2731 100%)',
        },
        borderWidth: 0.5,
        borderColor: { default: '#9eacbb', dark: '#46566a' },
        boxShadow: 'inset 0 1px 0 rgba(255,255,255,0.7)',
        overflow: 'hidden',
      },
    },
    'retro.conversation.identity': {
      style: {
        borderBottomWidth: 0.5,
        borderBottomColor: RULE,
        backgroundColor: { default: '#f7f9fb', dark: '#2a3644' },
        backgroundImage: {
          default: 'linear-gradient(180deg, #fdfefe, #e8edf3)',
          dark: 'linear-gradient(180deg, #344253, #252f3b)',
        },
      },
    },
    'retro.conversation.toolbar': {
      style: {
        ...BAR,
        '--color10': '#c4d1df',
        '--color11': '#e1eaf4',
        '--color12': RETRO_BAR_TEXT,
      },
    },
    'chat.header.subtitle': { style: { color: QUIET } },
    'chat.user-bubble': {
      style: {
        backgroundColor: { default: '#eaf2fa', dark: '#273d53', pending: '#d7e5f4', 'dark:pending': '#304b65' },
        borderRadius: 7,
        borderWidth: 0.5,
        borderColor: { default: '#bacdde', dark: '#46617b' },
      },
    },
    'composer.glass': { style: { ...BAR, borderRadius: 6 } },
    'composer.key': { style: BUTTON },
    'composer.send': {
      style: {
        ...BLUE_BUTTON,
        opacity: { default: 0.60, ready: 1, 'active:ready': 0.74 },
      },
    },
    'composer.input': {
      style: {
        backgroundColor: RETRO_INPUT,
        borderRadius: 5,
        borderWidth: 1,
        borderColor: '#192c40',
        boxShadow: 'inset 0 1px 3px rgba(19,32,51,0.22)',
        color: RETRO_INPUT_TEXT,
      },
    },
  },
})
