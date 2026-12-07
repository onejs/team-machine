// The app background tint is a desktop-only surface (see appTint.desktop.ts).
// Web paints its chrome with ordinary opaque backgrounds, so there is nothing to
// tint and this is a no-op.
export function setAppTint(_color: string | null) {}
