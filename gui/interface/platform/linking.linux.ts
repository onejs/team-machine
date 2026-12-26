// the Linux app runs inside Bun. The desktop host's openURL call returns false.
declare const Bun: {
  spawn(args: string[], options: { stdin: 'ignore'; stdout: 'ignore'; stderr: 'ignore' }): { exited: Promise<number> }
}

export const Linking = {
  initialURL: async () => null,
  async open(url: string) {
    if (!['https:', 'http:', 'mailto:'].includes(new URL(url).protocol)) throw new Error('Unsupported link.')
    const opener = Bun.spawn(['xdg-open', url], { stdin: 'ignore', stdout: 'ignore', stderr: 'ignore' })
    if (await opener.exited !== 0) throw new Error('Could not open the link.')
  },
  subscribe(_receive: (url: string) => void) {
    return () => {}
  },
}
