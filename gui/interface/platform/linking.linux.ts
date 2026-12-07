import { One } from 'one'

const linux = One as unknown as { openURL(url: string): Promise<void> }

export const Linking = {
  initialURL: async () => null,
  open: (url: string) => linux.openURL(url),
  subscribe(_receive: (url: string) => void) {
    return () => {}
  },
}
