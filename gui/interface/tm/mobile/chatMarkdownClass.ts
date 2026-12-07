import '../markdown.css'
import { IS_MOBILE } from '~/features/tm/platform'

export function chatMarkdownClass(compact = false, retro = false): string {
  return `tm-md${IS_MOBILE ? ' tm-md-phone' : ''}${compact ? ' tm-md-compact' : ''}${retro ? ' tm-md-retro' : ''}`
}
