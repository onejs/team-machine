// iOS uses the native SwiftUI borderless create sheet; macOS uses native AppKit controls inside the shared dialog.
export const MOBILE_CREATE_SHEET = process.env.ONE_PLATFORM === 'ios'

