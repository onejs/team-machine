import { defineSkin } from 'one/skin'
import leverDark from '../../assets/skins/te/lever-dark@3x.webp?url'
import leverLight from '../../assets/skins/te/lever-light@3x.webp?url'
import {
  CHAT_ROLLOFF_WGSL,
  GLASS_COVER_WGSL,
  GLASS_TOP_WGSL,
  KEYCAP_3D_WGSL,
  METAL_PLATE_WGSL,
} from './teShaders'

// Teenage Engineering hardware skin for Team Machine, authored directly on
// One v3's `one/skin` primitives and modeled on Contrast's three materials:
//
//   1. Metal   — bead-blasted pure neutral grey console plate
//   2. Glass   — full-bleed flushed black LCD top display with 14-segment readout
//   3. Plastic — soft neumorphic matte ABS bubbles & composer with black-inset clicky keys
//
// Signal orange (#ec5b2b) is spent on the send and new chat keys, a chosen chip and the lit pilot lamps.

import { TE_FONT_LCD, TE_FONT_MECH, TE_FONT_UI, TE_GROUND, TE_LCD_INK, TE_SIGNAL } from './skinTokens'
export { TE_FONT_LCD, TE_FONT_MECH, TE_FONT_UI, TE_GROUND, TE_LCD_INK, TE_SIGNAL }

// the kit's recessed channel a row of keys stands in, shared with contrast.dev: a shaded
// grey floor, its top and left walls in shade and its far lip lit
const KEY_WELL = {
  backgroundImage: {
    default: 'linear-gradient(135deg, #c6c6c4, #b8b8b6)',
    dark: 'linear-gradient(135deg, #1f1f1f, #131313)',
  },
  boxShadow: {
    default: 'inset 1px 1px 1.5px rgba(0,0,0,0.16), inset 0 3px 3px -2px rgba(0,0,0,0.16), inset -1px -1px 0 rgba(255,255,255,0.6), 0 1px 0 rgba(255,255,255,0.95)',
    dark: 'inset 1px 1px 1.5px rgba(0,0,0,0.8), inset 0 3px 3px -2px rgba(0,0,0,0.8), inset -1px -1px 0 rgba(255,255,255,0.045), 0 1px 0 rgba(255,255,255,0.07)',
  },
} as const

// the signal colour moulded through, for a chosen chip
const SIGNAL_PANEL = {
  backgroundColor: { default: TE_SIGNAL, dark: '#c94a1f' },
  backgroundImage: {
    default: 'linear-gradient(160deg, rgba(255,214,190,0.22) 0%, rgba(255,255,255,0) 48%, rgba(60,10,0,0.14) 100%)',
    dark: 'linear-gradient(160deg, rgba(255,214,190,0.12) 0%, rgba(255,255,255,0) 48%, rgba(30,6,0,0.3) 100%)',
  },
} as const

// Material 3: the matte ABS of raised cards: a lit top edge and a soft drop onto the plate
const PLASTIC_CARD = {
  backgroundColor: { default: '#e6e6e4', dark: '#202022' },
  boxShadow: {
    default: [
      'inset 0 1px 0 rgba(255,255,255,0.95)',
      'inset 1px 0 0 rgba(255,255,255,0.6)',
      'inset 0 -1px 0 rgba(0,0,0,0.1)',
      '0 0 0 1px rgba(0,0,0,0.13)',
      '0 2px 0 rgba(0,0,0,0.05)',
      '2px 6px 14px -6px rgba(0,0,0,0.14)',
    ].join(', '),
    dark: [
      'inset 0 1px 0 rgba(255,255,255,0.11)',
      'inset 1px 0 0 rgba(255,255,255,0.05)',
      'inset 0 -1px 0 rgba(0,0,0,0.6)',
      '0 0 0 1px rgba(0,0,0,0.85)',
      '0 2px 0 rgba(0,0,0,0.5)',
      '2px 8px 18px -6px rgba(0,0,0,0.6)',
    ].join(', '),
  },
} as const

export const teHardwareSkin = defineSkin({
  name: 'te-hardware',
  scale: 1,
  sheets: {
    'lever-light': { src: leverLight, width: 408, height: 162, rendering: 'auto' },
    'lever-dark': { src: leverDark, width: 408, height: 162, rendering: 'auto' },
  },
  motion: {
    tactile: { kind: 'spring', stiffness: 520, damping: 34, mass: 0.9 },
    detent: { kind: 'spring', stiffness: 420, damping: 28, mass: 1 },
  },
  parts: {
    // ── Material 1: Bead-blasted aluminum console ground ─────────────────────
    'app.ground': {
      style: {
        backgroundColor: { default: TE_GROUND.light, dark: TE_GROUND.dark },
        pointerEvents: 'none',
        zIndex: 0,
      },
      layers: [
        {
          slot: 'underlay',
          anchor: 'fill',
          shader: {
            source: METAL_PLATE_WGSL,
            uniforms: {
              dark: { state: 'dark' },
            },
          },
        },
      ],
    },

    // ── Material 2: Full-bleed flushed black LCD cover glass (Contrast GlassTop + GlassCover)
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
            source: GLASS_TOP_WGSL,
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
            source: GLASS_COVER_WGSL,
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

    // recessed milled gap + 3D cylindrical metal roll-off lip bending live scrolling
    // chat content around the top edge before it disappears under the glass LCD.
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
            source: CHAT_ROLLOFF_WGSL,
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

    // compact header glass fallback (used on pending/error back pill)
    'chat.header.glass': {
      style: {
        backgroundColor: '#050505',
        borderRadius: 12,
        boxShadow: {
          default: '0 0 0 1px #000000, 0 1.5px 0 0.5px rgba(255, 255, 255, 0.85)',
          dark: '0 0 0 1px #000000, 0 1.5px 0 0.5px rgba(255, 255, 255, 0.08)',
        },
      },
    },

    'chat.header.frame': {
      style: {
        borderRadius: 12,
        color: TE_LCD_INK,
      },
    },

    'chat.header.title': {
      style: {
        fontFamily: TE_FONT_LCD,
        color: TE_LCD_INK,
        fontWeight: '400',
        letterSpacing: 0.6,
        textShadow: '0 0 6px rgba(241, 239, 233, 0.45)',
      },
    },

    'chat.header.title-ghost': {
      style: {
        fontFamily: TE_FONT_LCD,
        color: TE_LCD_INK,
        fontWeight: '400',
        letterSpacing: 0.6,
        opacity: 0.08,
      },
    },

    'chat.header.subtitle': {
      style: {
        fontFamily: TE_FONT_MECH,
        color: '#a9abaf',
        letterSpacing: 0.7,
        textTransform: 'uppercase',
      },
    },

    // ── Material 3: Soft neumorphic matte ABS composer + black-inset keywell ─
    'composer.content': {
      style: {
        paddingBottom: 0,
        overflow: 'visible',
      },
    },

    'composer.card': {
      style: {
        boxShadow: 'none',
        borderRadius: 12,
        overflow: 'visible',
        paddingBottom: 2,
      },
    },

    'composer.surface': {
      style: {
        borderRadius: 12,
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

    // replaces iOS.GlassEffect on the mobile composer with the exact same soft
    // neumorphic matte ABS surface as the chat user bubble, with crisp 12px
    // corners and buttons inset cleanly inside.
    'composer.glass': {
      style: {
        borderRadius: 12,
        // flush, it sits square on the dock under it
        borderBottomLeftRadius: { default: 12, flush: 0 },
        borderBottomRightRadius: { default: 12, flush: 0 },
        borderWidth: 0,
        backgroundColor: {
          default: '#e6e6e4',
          dark: '#252527',
        },
        backgroundImage: {
          default: 'linear-gradient(155deg, rgba(255,255,255,0.68) 0%, rgba(255,255,255,0) 52%, rgba(0,0,0,0.04) 100%)',
          dark: 'linear-gradient(155deg, rgba(255,255,255,0.10) 0%, rgba(255,255,255,0) 50%, rgba(0,0,0,0.28) 100%)',
        },
        boxShadow: {
          default: [
            '-3px -3px 8px rgba(255,255,255,0.9)',
            '4px 6px 12px rgba(0,0,0,0.14)',
            'inset 1px 1px 1px rgba(255,255,255,0.92)',
            'inset -1px -1px 2px rgba(0,0,0,0.06)',
          ].join(', '),
          dark: [
            '-2px -2px 7px rgba(255,255,255,0.075)',
            '4px 6px 14px rgba(0,0,0,0.7)',
            'inset 1px 1px 0 rgba(255,255,255,0.16)',
            'inset -1px -1px 2px rgba(0,0,0,0.52)',
          ].join(', '),
        },
      },
      cues: [{ on: { state: 'focused' }, haptic: 'light' }],
    },

    // tight, shallow gray recessed channel modeled on Contrast's `.hw-channel`
    // (soft top-left inner shading, crisp bottom lip eave, snug CNC clearance)
    // the keys stand in the kit's recessed channel, as contrast.dev's key grid
    'composer.keywell': {
      style: {
        display: 'flex',
        flexDirection: 'row',
        alignItems: 'center',
        gap: 2,
        paddingTop: 1.5,
        paddingLeft: 1.5,
        paddingRight: 1.5,
        paddingBottom: 1.5,
        borderRadius: 7.5,
        ...KEY_WELL,
      },
    },

    // individual 3D sculpted matte neutral-gray PBT/ABS keycap seated inside the
    // milled dark keywell; physically plunges into the socket via spring `press` uniform
    'composer.key': {
      style: {
        position: 'relative',
        width: 36,
        height: 32,
        borderRadius: 6,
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
            source: KEYCAP_3D_WGSL,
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

    // molded 3D send keycap sitting flush at the right end of the dark inset keywell
    'composer.send': {
      style: {
        position: 'relative',
        width: 42,
        height: 32,
        borderRadius: 6,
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
            source: KEYCAP_3D_WGSL,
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

    // recessed matte ABS hardware pill for global glass fallback
    'ios.glass': {
      style: {
        backgroundColor: { default: '#e6e6e4', dark: '#222224' },
        boxShadow: {
          default: '-2px -2px 6px rgba(255,255,255,0.85), 3px 4px 8px rgba(0,0,0,0.12)',
          dark: '-2px -2px 6px rgba(255,255,255,0.05), 3px 4px 10px rgba(0,0,0,0.6)',
        },
      },
    },

    // ── Chat user message bubble: soft neumorphic matte ABS pad ────────────
    'chat.user-bubble': {
      style: {
        borderRadius: 16,
        borderWidth: 0,
        backgroundColor: {
          default: '#e4e4e2',
          dark: '#222224',
        },
        backgroundImage: {
          default: 'linear-gradient(155deg, rgba(255,255,255,0.65) 0%, rgba(255,255,255,0) 52%, rgba(0,0,0,0.04) 100%)',
          dark: 'linear-gradient(155deg, rgba(255,255,255,0.06) 0%, rgba(255,255,255,0) 52%, rgba(0,0,0,0.22) 100%)',
        },
        boxShadow: {
          default: [
            '-3px -3px 7px rgba(255,255,255,0.85)',
            '4px 5px 10px rgba(0,0,0,0.13)',
            'inset 1px 1px 1px rgba(255,255,255,0.88)',
            'inset -1px -1px 2px rgba(0,0,0,0.06)',
          ].join(', '),
          dark: [
            '-2px -2px 6px rgba(255,255,255,0.05)',
            '4px 6px 12px rgba(0,0,0,0.62)',
            'inset 1px 1px 1px rgba(255,255,255,0.09)',
            'inset -1px -1px 2px rgba(0,0,0,0.45)',
          ].join(', '),
        },
      },
    },

    // ── Overview list: clean rows straight on the bead-blasted plate + Contrast font
    'overview.title': {
      style: {
        fontFamily: TE_FONT_UI,
        letterSpacing: -0.15,
      },
    },

    // recessed matte pilot LED indicator (used beside the Settings 3D lever switch)
    'overview.led': {
      style: {
        width: 7,
        height: 7,
        borderRadius: 999,
        backgroundColor: {
          default: '#a8a8a6',
          dark: '#3a3a3c',
          lit: TE_SIGNAL,
          'dark:lit': TE_SIGNAL,
        },
        boxShadow: {
          default: 'inset 0 1px 1.5px rgba(0,0,0,0.45), 0 1px 0 rgba(255,255,255,0.85)',
          dark: 'inset 0 1px 1.5px rgba(0,0,0,0.75), 0 1px 0 rgba(255,255,255,0.08)',
          lit: 'inset 0 1px 1px rgba(70,20,0,0.4), 0 1px 0 rgba(255,255,255,0.85)',
          'dark:lit': 'inset 0 1px 1px rgba(70,20,0,0.5), 0 1px 0 rgba(255,255,255,0.08)',
        },
      },
    },

    // the console's bottom strip: the composer's matte plastic, flat and edge to edge,
    // holding the tab keys
    'hardware.tabs': {
      style: {
        backgroundColor: { default: '#e6e6e4', dark: '#252527' },
        backgroundImage: {
          default: 'linear-gradient(180deg, rgba(255,255,255,0.55) 0%, rgba(255,255,255,0) 40%, rgba(0,0,0,0.03) 100%)',
          dark: 'linear-gradient(180deg, rgba(255,255,255,0.07) 0%, rgba(255,255,255,0) 40%, rgba(0,0,0,0.22) 100%)',
        },
        boxShadow: {
          default: 'inset 0 1px 0 rgba(255,255,255,0.95), 0 -1px 0 rgba(0,0,0,0.12), 0 -6px 16px rgba(0,0,0,0.06)',
          dark: 'inset 0 1px 0 rgba(255,255,255,0.08), 0 -1px 0 rgba(0,0,0,0.7), 0 -6px 16px rgba(0,0,0,0.3)',
        },
      },
    },

    // a row of keys sits in one channel, a gap between each key
    'hardware.keys.well': { style: { borderRadius: 8, ...KEY_WELL } },

    // a chip is a small moulded cap: a place to go in plastic, a chosen one in signal
    'chip.outline': { style: { borderRadius: 6, borderWidth: 0, ...PLASTIC_CARD } },
    'chip.filled': {
      style: {
        borderRadius: 6,
        borderWidth: 0,
        color: '#fff7f0',
        ...SIGNAL_PANEL,
        boxShadow: 'inset 0 1px 0 rgba(255,226,208,0.6), 0 0 0 1px rgba(90,24,0,0.35), 0 2px 0 rgba(90,24,0,0.3)',
      },
    },

    // ── Settings panel: bead-blasted plate with recessed seams ──────────────
    'settings.section': { style: { borderRadius: 14, ...PLASTIC_CARD } },
    // a tab page's tiles use a crisp matte plastic face without blurred drop shadows so
    // scrolling grids stay flat and avoid per-tile shadow passes at 120Hz
    'tile.card': {
      style: {
        backgroundColor: PLASTIC_CARD.backgroundColor,
        borderWidth: 1,
        borderColor: { default: 'rgba(0,0,0,0.13)', dark: 'rgba(255,255,255,0.09)' },
      },
    },
    // floating PiP cards & Feed mini-PiP modules: sculpted matte ABS casing with soft sheen
    'hardware.card': {
      style: {
        ...PLASTIC_CARD,
        backgroundImage: {
          default: 'linear-gradient(160deg, rgba(255,255,255,0.62) 0%, rgba(255,255,255,0) 48%, rgba(0,0,0,0.035) 100%)',
          dark: 'linear-gradient(160deg, rgba(255,255,255,0.08) 0%, rgba(255,255,255,0) 46%, rgba(0,0,0,0.28) 100%)',
        },
        overflow: 'hidden',
      },
    },
    // etched group divider on the bead-blasted aluminum console plate
    'hardware.group': {
      style: {
        borderBottomWidth: 0.5,
        borderBottomColor: { default: 'rgba(0,0,0,0.12)', dark: 'rgba(255,255,255,0.08)' },
      },
    },
    'hardware.group.title': {
      style: {
        fontFamily: TE_FONT_MECH,
        letterSpacing: 0.4,
        color: { default: '#484846', dark: '#a6a6a8' },
      },
    },
    // a grouped list's rows share one plastic face, without the per-card relief
    'inset.card': { style: { backgroundColor: PLASTIC_CARD.backgroundColor } },

    // ── 3D Blender-rendered knurled steel toggle switch (UI.Switch!) ────
    // 10-frame 6x3 Blender sprite grid driven at 60fps by One's detent spring
    'hardware.switch': {
      style: {
        width: 68,
        height: 54,
        borderRadius: 10,
        backgroundColor: 'transparent',
        borderWidth: 0,
        padding: 0,
        cursor: 'pointer',
      },
      strip: {
        sheet: { default: 'lever-light', dark: 'lever-dark' },
        at: [0, 0],
        size: [68, 54],
        step: [68, 54],
        columns: 6,
        count: 10,
        value: 'checked',
        min: 0,
        max: 1,
      },
      motion: 'detent',
      cues: [
        { on: { state: 'checked', equals: true }, haptic: 'medium' },
        { on: { state: 'checked', equals: false }, haptic: 'light' },
      ],
    },

    'hardware.switch.thumb': {
      style: {
        display: 'none',
      },
    },
  },
})
