import type { ReactNode } from 'react'
import appleTouchIcon from '../../assets/apple-touch-icon.png?url'
import favicon from '../../assets/favicon.png?url'

export default function Document({ children }: { children: ReactNode }) {
  return (
    <html lang="en">
      <head>
        <meta charSet="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
        <meta name="theme-color" content="#141417" />
        <meta name="robots" content="noindex" />
        <link rel="icon" type="image/png" href={favicon} />
        <link rel="apple-touch-icon" href={appleTouchIcon} />
      </head>
      <body>{children}</body>
    </html>
  )
}
