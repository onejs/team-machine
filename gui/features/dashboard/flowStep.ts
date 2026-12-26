// one step of a flow that runs elsewhere and reports back: signing in, adding a Mac
export type FlowStep = {
  title: string
  detail?: string
  // a one-time link to hand to another device
  link?: string
  busy?: boolean
  done?: boolean
  action?: { label: string; run: () => void }
}
