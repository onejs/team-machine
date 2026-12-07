import { One } from 'one'
import * as UI from 'one/ui'
import contrastBold from '../../assets/skins/te/fonts/Contrast-Bold.ttf?url'
import contrastMedium from '../../assets/skins/te/fonts/Contrast-Medium.ttf?url'
import contrastRegular from '../../assets/skins/te/fonts/Contrast-Regular.ttf?url'
import contrastSemiBold from '../../assets/skins/te/fonts/Contrast-SemiBold.ttf?url'
import dseg14 from '../../assets/skins/te/fonts/DSEG14Classic-Regular.ttf?url'
import juraMedium from '../../assets/skins/te/fonts/Jura-Medium.ttf?url'

let started = false

// registers Contrast's display, geometric UI, and 14-segment LCD fonts into
// Peach's native font registry on mount; Peach invalidates text layout as each
// face lands so first paint stays unblocked.
export function loadSkinFonts(): void {
  if (started) return
  started = true
  if (One.platform === 'web') {
    void UI.Fonts.load({
      Contrast: contrastRegular,
      Jura: juraMedium,
      'DSEG14 Classic': dseg14,
    }).catch(() => {
      // font fetch failures leave system fallbacks intact
    })
    return
  }
  void UI.Fonts.load({
    'Contrast-Regular': contrastRegular,
    'Contrast-Medium': contrastMedium,
    'Contrast-SemiBold': contrastSemiBold,
    'Contrast-Bold': contrastBold,
    'Jura-Medium': juraMedium,
    'DSEG14Classic-Regular': dseg14,
  }).catch((error) => {
    console.warn('loadSkinFonts failed', error)
  })
}
