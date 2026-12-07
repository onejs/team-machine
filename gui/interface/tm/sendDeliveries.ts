import type { SendHold } from '~/features/tm/data/message/mutations'

export type SendDelivery = { urgent?: boolean; hold?: SendHold }

// when a send lands, offered by holding (or right-clicking) send on every platform.
// interrupt is offered on an idle agent too: a remote session's roster state lags
// its owner, and on an idle agent it just sends.
export function sendDeliveryChoices(laterMinutes: number) {
  return [
    {
      id: '__interrupt-send',
      title: 'Interrupt and Send',
      subtitle: 'Stops any turn in progress first',
      delivery: (): SendDelivery => ({ urgent: true }),
    },
    {
      id: '__turn-end-send',
      title: 'Send After Turn',
      subtitle: 'Lands when the agent finishes what it is doing',
      delivery: (): SendDelivery => ({ hold: { until: 'turn_end' } }),
    },
    {
      id: '__next-wake-send',
      title: 'Send on Next Wake',
      subtitle: 'Waits until something else wakes the agent',
      delivery: (): SendDelivery => ({ hold: { until: 'next_wake' } }),
    },
    {
      id: '__send-later',
      title: `Send in ${laterMinutes} Min`,
      subtitle: 'Or sooner, when the agent next wakes',
      delivery: (): SendDelivery => ({ hold: { until: 'deadline', at_ms: Date.now() + laterMinutes * 60_000 } }),
    },
  ]
}
