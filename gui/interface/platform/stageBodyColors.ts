import { STAGE_BODY_DARK, STAGE_BODY_LIGHT } from '../../theme/stageTokens'

export const STAGE_WEBVIEW_BODY_LIGHT = STAGE_BODY_LIGHT
export const STAGE_WEBVIEW_BODY_DARK = STAGE_BODY_DARK
export const stageBodyBackground = (scheme: 'light' | 'dark') =>
  scheme === 'dark' ? STAGE_WEBVIEW_BODY_DARK : STAGE_WEBVIEW_BODY_LIGHT
