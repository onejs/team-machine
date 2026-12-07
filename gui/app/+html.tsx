/** @jsxImportSource react */
import { APP_NAME } from '~/constants'
import type { ReactNode } from 'react'
import appleTouchIcon from '../assets/apple-touch-icon.png?url'
import favicon from '../assets/favicon.png?url'

export default function Document({ children }: { children: ReactNode }) {
  return (
    <html lang="en-US">
      <head>
        <meta charSet="utf-8" />
        <meta httpEquiv="X-UA-Compatible" content="IE=edge" />
        <meta
          name="viewport"
          content="width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no"
        />
        <link rel="icon" type="image/png" href={favicon} />
        <link rel="apple-touch-icon" href={appleTouchIcon} />
        <title>{APP_NAME}</title>
        {/* chrome lacks the ui-monospace generic and falls back to serif; the faces below alias it */}
        <style>{`html,body{height:100%} body{margin:0;overflow:hidden;display:flex;flex-direction:column} textarea{resize:none}
:where(button,[role='button'],[role='checkbox'],[role='switch'],[role='tab'],[role='option'],[data-tm-clickable='true']){cursor:pointer}
:where(button:disabled,[aria-disabled='true']){cursor:default}
.tm-wrap-long-tokens{overflow-wrap:anywhere}
:root{color-scheme:light dark;--ab-stage-body:#ebebeb;--ab-text:#212121;--ab-text-dim:#6d6d6d}
@media (prefers-color-scheme:dark){:root{--ab-stage-body:#060606;--ab-text:#e5e5e5;--ab-text-dim:#737373}}
@font-face{font-family:"ui-monospace";src:local("SFMono-Regular"),local("Menlo-Regular"),local("Consolas"),local("DejaVuSansMono")}
@font-face{font-family:"ui-monospace";font-weight:700;src:local("SFMono-Bold"),local("Menlo-Bold"),local("Consolas-Bold"),local("DejaVuSansMono-Bold")}`}</style>
      </head>
      <body>{children}</body>
    </html>
  )
}
