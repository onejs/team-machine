import { defineSkin } from 'one/skin'
import {
  CHROME_BUBBLE_WGSL,
  CHROME_COMPOSER_WGSL,
  CHROME_DISPLAY_FRAME_WGSL,
  CHROME_DOCK_WGSL,
  CHROME_GROUND_WGSL,
  CHROME_HUD_COVER_WGSL,
  CHROME_HUD_TOP_WGSL,
  CHROME_KEYCAP_WGSL,
  CHROME_ROLLOFF_WGSL,
  CHROME_SECTION_WGSL,
} from './chromeShaders'

// Y2K Liquid Chrome skin for Team Machine iOS, built on One v3's `one/skin`
// WGSL shaders:
//   1. Molten Chrome — gyro-reactive liquid-mercury spiky organic frames & bezels
//   2. Retro LCD     — pale sage-silver Winamp/LCD inner panels (light) & obsidian studio void (dark)
//   3. Acid Lime     — glossy Y2K aqua-gel lime Send button & glowing live status LEDs

import { CHROME_ACID, CHROME_FONT_MONO, CHROME_FONT_UI, CHROME_GROUND } from './skinTokens'
export { CHROME_ACID, CHROME_FONT_MONO, CHROME_FONT_UI, CHROME_GROUND }

export const y2kChromeSkin = defineSkin({
  name: 'y2k-chrome',
  scale: 1,
  motion: {
    tactile: { kind: 'spring', stiffness: 520, damping: 32, mass: 0.88 },
    detent: { kind: 'spring', stiffness: 420, damping: 28, mass: 1 },
  },
  parts: {
    // ── Ground: pale sage-silver retro LCD (light) / deep obsidian studio void (dark)
    'app.ground': {
      style: {
        backgroundColor: { default: CHROME_GROUND.light, dark: CHROME_GROUND.dark },
        pointerEvents: 'none',
        zIndex: 0,
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: CHROME_GROUND_WGSL,
            uniforms: {
              dark: { state: 'dark' },
            },
          },
        },
      ],
    },

    // ── Full-screen molten liquid-chrome perimeter bezel (top, sides, bottom + corner barbs)
    'app.bezel': {
      style: {
        backgroundColor: 'transparent',
        pointerEvents: 'none',
      },
      layers: [
        {
          slot: 'overlay',
          anchor: 'fill',
          shader: {
            source: CHROME_DISPLAY_FRAME_WGSL,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
              tiltX: { state: 'tiltX' },
              tiltY: { state: 'tiltY' },
              cornerRadius: { state: 'cornerRadius' },
            },
          },
        },
      ],
    },

    // ── Sculpted molten liquid-chrome floating dock / bar capsule (replaces Liquid Glass!)
    'chrome.dock': {
      style: {
        position: 'relative',
        backgroundColor: 'transparent',
        borderRadius: 22,
        overflow: 'visible',
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: CHROME_DOCK_WGSL,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
              tiltX: { state: 'tiltX' },
              tiltY: { state: 'tiltY' },
            },
          },
        },
      ],
    },

    // ── Sculpted molten liquid-chrome organic spiky top HUD + recessed sage LCD
    'chat.lcd.top': {
      style: {
        backgroundColor: 'transparent',
        pointerEvents: 'none',
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: CHROME_HUD_TOP_WGSL,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
              edgeGap: { state: 'edgeGap' },
              topRadius: { state: 'topRadius' },
              bottomRadius: { state: 'bottomRadius' },
              lipBelow: { state: 'lipBelow' },
              glowY: { state: 'glowY' },
            },
          },
        },
      ],
    },

    // live gyro-reactive liquid-chrome specular sheen over the header bezel & LCD
    'chat.lcd.cover': {
      style: {
        backgroundColor: 'transparent',
        pointerEvents: 'none',
      },
      layers: [
        {
          slot: 'overlay',
          anchor: 'fill',
          shader: {
            source: CHROME_HUD_COVER_WGSL,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
              tiltX: { state: 'tiltX' },
              tiltY: { state: 'tiltY' },
              edgeGap: { state: 'edgeGap' },
              topRadius: { state: 'topRadius' },
              bottomRadius: { state: 'bottomRadius' },
              lipBelow: { state: 'lipBelow' },
            },
          },
        },
      ],
    },

    // hanging liquid-chrome corner tendrils framing the top of the scrolling chat feed
    'chat.rolloff': {
      style: {
        backgroundColor: 'transparent',
        pointerEvents: 'none',
      },
      layers: [
        {
          slot: 'overlay',
          anchor: 'fill',
          shader: {
            source: CHROME_ROLLOFF_WGSL,
            effect: true,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
              edgeGap: { state: 'edgeGap' },
              topRadius: { state: 'topRadius' },
              bottomRadius: { state: 'bottomRadius' },
              gapHeight: { state: 'gapHeight' },
              rollHeight: { state: 'rollHeight' },
              lcdHeight: { state: 'lcdHeight' },
            },
          },
        },
      ],
    },

    'chat.header.glass': {
      style: {
        backgroundColor: { default: '#b7dcc4', dark: '#091f14' },
        borderRadius: 14,
        boxShadow: {
          default: 'inset 0 1px 0 rgba(255,255,255,0.92), 0 0 0 1.5px #3f4b46, 0 3px 10px rgba(0,0,0,0.24)',
          dark: 'inset 0 1px 0 rgba(138,230,160,0.28), 0 0 0 1.5px #768882, 0 4px 16px rgba(0,0,0,0.82)',
        },
      },
    },

    'chat.header.frame': {
      style: {
        borderRadius: 14,
        color: { default: '#081c11', dark: '#eafff2' },
      },
    },

    'chat.header.title': {
      style: {
        fontFamily: CHROME_FONT_UI,
        color: { default: '#07190f', dark: '#eafff2' },
        fontWeight: '700',
        letterSpacing: 0.3,
      },
    },

    'chat.header.title-ghost': {
      style: {
        display: 'none',
      },
    },

    'chat.header.subtitle': {
      style: {
        fontFamily: CHROME_FONT_MONO,
        color: { default: '#475248', dark: '#99ab9b' },
        letterSpacing: 0.4,
      },
    },

    // ── Molten liquid-chrome spiky organic bezel composer ────────────────────
    'composer.content': {
      style: {
        paddingBottom: 0,
        overflow: 'visible',
      },
    },

    'composer.card': {
      style: {
        boxShadow: 'none',
        borderRadius: 15,
        overflow: 'visible',
        paddingBottom: 2,
      },
    },

    'composer.surface': {
      style: {
        borderRadius: 15,
        borderWidth: 0,
        borderColor: 'transparent',
        overflow: 'visible',
        backgroundColor: 'transparent',
      },
    },

    'composer.fill': {
      style: {
        display: 'none',
      },
    },

    // gyro-reactive molten liquid-chrome spiky organic bezel wrapping the composer
    'composer.glass': {
      style: {
        borderRadius: 15,
        borderWidth: 0,
        backgroundColor: 'transparent',
        backgroundImage: 'none',
        boxShadow: 'none',
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: CHROME_COMPOSER_WGSL,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
              tiltX: { state: 'tiltX' },
              tiltY: { state: 'tiltY' },
            },
          },
        },
      ],
      cues: [{ on: { state: 'focused' }, haptic: 'light' }],
    },

    // recessed dark anodized metallic pill channel inside the chrome composer
    'composer.keywell': {
      style: {
        display: 'flex',
        flexDirection: 'row',
        alignItems: 'center',
        gap: 3,
        paddingTop: 2,
        paddingLeft: 2,
        paddingRight: 2,
        paddingBottom: 2,
        borderRadius: 11,
        backgroundColor: { default: '#adb7aa', dark: '#0e1115' },
        backgroundImage: {
          default: 'linear-gradient(180deg, rgba(10,16,14,0.22) 0%, rgba(10,16,14,0.06) 50%, rgba(255,255,255,0.22) 100%)',
          dark: 'linear-gradient(180deg, rgba(0,0,0,0.62) 0%, rgba(0,0,0,0.20) 55%, rgba(200,220,255,0.08) 100%)',
        },
        boxShadow: {
          default: 'inset 0 1.5px 2.5px rgba(0,0,0,0.28), 0 1px 0 rgba(255,255,255,0.85)',
          dark: 'inset 0 1.5px 3px rgba(0,0,0,0.85), 0 1px 0 rgba(190,210,235,0.16)',
        },
      },
    },

    // beveled Y2K liquid-chrome capsule button
    'composer.key': {
      style: {
        position: 'relative',
        width: 36,
        height: 32,
        borderRadius: 10,
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        backgroundColor: 'transparent',
        backgroundImage: 'none',
        boxShadow: 'none',
        opacity: { default: 1, active: 1 },
        overflow: 'visible',
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: CHROME_KEYCAP_WGSL,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
              press: { state: 'press' },
              tiltX: { state: 'tiltX' },
              tiltY: { state: 'tiltY' },
              ready: { state: 'ready' },
            },
          },
        },
      ],
    },

    // glossy Y2K acid-lime aqua-gel Send pill (ready=1) / brushed chrome capsule (ready=0)
    'composer.send': {
      style: {
        position: 'relative',
        width: 44,
        height: 32,
        borderRadius: 10,
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        backgroundColor: 'transparent',
        backgroundImage: 'none',
        boxShadow: 'none',
        opacity: { default: 1, active: 1 },
        overflow: 'visible',
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: CHROME_KEYCAP_WGSL,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
              press: { state: 'press' },
              tiltX: { state: 'tiltX' },
              tiltY: { state: 'tiltY' },
              ready: { state: 'ready' },
            },
          },
        },
      ],
      cues: [{ on: { state: 'ready' }, haptic: 'selection' }],
    },

    // chrome metallic emerald-glass pill for global glass fallback
    'ios.glass': {
      style: {
        backgroundColor: { default: '#c5e2d0', dark: '#0a1f14' },
        backgroundImage: {
          default: 'linear-gradient(180deg, rgba(255,255,255,0.82) 0%, rgba(182,226,198,0.48) 46%, rgba(102,164,126,0.36) 52%, rgba(205,244,216,0.68) 100%)',
          dark: 'linear-gradient(180deg, rgba(160,255,200,0.22) 0%, rgba(14,52,32,0.52) 48%, rgba(4,16,10,0.78) 52%, rgba(48,148,84,0.26) 100%)',
        },
        boxShadow: {
          default: 'inset 0 1px 0 rgba(255,255,255,0.95), 0 0 0 1px rgba(32,48,40,0.48), 0 3px 8px rgba(0,0,0,0.20)',
          dark: 'inset 0 1px 0 rgba(160,255,200,0.28), 0 0 0 1px rgba(132,160,148,0.45), 0 4px 12px rgba(0,0,0,0.78)',
        },
      },
    },

    // ── User chat bubble: sculpted molten liquid-chrome framed sage/obsidian capsule ────
    'chat.user-bubble': {
      style: {
        borderRadius: 15,
        borderWidth: 0,
        backgroundColor: 'transparent',
        backgroundImage: 'none',
        boxShadow: 'none',
        overflow: 'visible',
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: CHROME_BUBBLE_WGSL,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
            },
          },
        },
      ],
    },

    // ── Overview title typography ────────────────────────────────────────────
    'overview.title': {
      style: {
        fontFamily: CHROME_FONT_UI,
        letterSpacing: -0.1,
      },
    },

    // glowing Y2K acid-lime status jewel LED (matches "@reathchris ● K-Ray / ● 2 running")
    'overview.led': {
      style: {
        width: 8,
        height: 8,
        borderRadius: 999,
        backgroundColor: {
          default: '#8f9990',
          dark: '#313940',
          lit: CHROME_ACID,
          'dark:lit': CHROME_ACID,
        },
        boxShadow: {
          default: 'inset 0 1px 1.5px rgba(0,0,0,0.45), 0 1px 0 rgba(255,255,255,0.85)',
          dark: 'inset 0 1px 1.5px rgba(0,0,0,0.8), 0 1px 0 rgba(200,220,245,0.15)',
          lit: 'inset 0 1px 1px rgba(255,255,255,0.75), 0 0 6px rgba(138,230,46,0.85), 0 0 0 1px rgba(42,96,12,0.55)',
          'dark:lit': 'inset 0 1px 1px rgba(255,255,255,0.8), 0 0 8px rgba(138,230,46,0.95), 0 0 0 1px rgba(42,96,12,0.7)',
        },
      },
    },

    // ── Settings panel: sculpted molten liquid-chrome spiky organic group bezels!
    'settings.section': {
      style: {
        borderRadius: 16,
        padding: 5,
        backgroundColor: 'transparent',
        backgroundImage: 'none',
        borderWidth: 0,
        boxShadow: 'none',
        overflow: 'visible',
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: CHROME_SECTION_WGSL,
            uniforms: {
              dark: { state: 'dark' },
              dpr: { state: 'dpr' },
              tiltX: { state: 'tiltX' },
              tiltY: { state: 'tiltY' },
            },
          },
        },
      ],
    },
  },
})
