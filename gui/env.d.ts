/// <reference types="vite/client" />

declare const __DEV__: boolean

// the emitted One app types omit the empty interface for the web environment.
interface OneStyleEnvironment {}

declare module '*?raw' {
  const source: string
  export default source
}
declare module '*?url' {
  const url: string
  export default url
}

declare module '*.jpg' {
  const src: { uri: string }
  export default src
}

declare module '*.jpeg' {
  const src: { uri: string }
  export default src
}

declare module '*.png' {
  const src: { uri: string }
  export default src
}

declare module '*.webp' {
  const src: { uri: string }
  export default src
}

declare module '*.gif' {
  const src: { uri: string }
  export default src
}

declare module '*.ttf' {
  const src: { uri: string }
  export default src
}

declare module '*.otf' {
  const src: { uri: string }
  export default src
}

declare module '*.svg' {
  const src: string
  export default src
}
