export const IS_ANDROID = process.env.ONE_PLATFORM === 'android'
export const IS_MOBILE = IS_ANDROID || process.env.ONE_PLATFORM === 'ios'
export const IS_MACOS = process.env.ONE_PLATFORM === 'macos'
export const IS_LINUX = process.env.ONE_PLATFORM === 'linux'
export const IS_WEB = process.env.ONE_PLATFORM === 'web'
export const IS_NON_MAC_DESKTOP = IS_WEB || IS_LINUX
