// ~/.local/bin is not on a fresh Mac's PATH, so the follow-on setup names the installed path.
export const INSTALL_COMMAND = 'curl -fsSL https://teammachine.sh/install.sh | sh && ~/.local/bin/tm setup'
// iOS onboarding ends with a QR scan, and tm setup defaults phone pairing to No.
export const INSTALL_AND_CONNECT_COMMAND = `${INSTALL_COMMAND} && ~/.local/bin/tm app connect --setup`
