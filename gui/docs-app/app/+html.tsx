import type { ReactNode } from 'react'
import appleTouchIcon from '../../assets/apple-touch-icon.png?url'
import favicon from '../../assets/favicon.png?url'
import ogImage from '../../assets/og.jpg?url'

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
        <meta property="og:site_name" content="Team Machine" />
        <meta property="og:image" content={`https://teammachine.sh${ogImage}`} />
        <meta property="og:image:width" content="2400" />
        <meta property="og:image:height" content="1260" />
        <meta name="twitter:card" content="summary_large_image" />
        <meta name="twitter:image" content={`https://teammachine.sh${ogImage}`} />
      </head>
      <body>{children}</body>
    </html>
  )
}
