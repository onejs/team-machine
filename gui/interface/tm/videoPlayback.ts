// read the mounted player directly at send time, without progress subscriptions.
export type VideoPlaybackHandle = {
  getCurrentTime: () => number | undefined
}
