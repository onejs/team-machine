import { runFleetLoopNow, setFleetLoopEnabled, useFleetLoops } from '~/features/tm/useFleetLoops'
import type { FleetLoopRow } from '~/features/tm/zeroSchema'
import { iOS } from 'one/ios'
import { NativeSection } from '~/ui/NativeChoice.ios'
import { clockTime } from '../../textUtils'

const Swift = iOS

export function FleetLoopsSection() {
  const { rows } = useFleetLoops()
  if (!rows.length) return null

  return (
    <NativeSection title="Recovery loops">
      {rows.map((loop) => {
        const lastRun = [
          loop.last_machine_id && `machine ${loop.last_machine_id}`,
          loop.last_task_id && `task ${loop.last_task_id}`,
          loop.last_session_id && `agent ${loop.last_session_id}`,
        ].filter(Boolean).join(', ')
        return (
          <Swift.VStack key={loop.loop_id} alignment="leading" spacing={5}>
            <Swift.Text text={loop.title} />
            <Swift.Text text={statusLabel(loop)} swiftStyle={{ font: 'subheadline', foregroundColor: 'secondary' }} />
            {lastRun ? <Swift.Text text={lastRun} swiftStyle={{ font: 'footnote', foregroundColor: 'secondary' }} /> : null}
            <Swift.HStack spacing={16}>
              <Swift.Button
                label="Run now"
                swiftStyle={{ buttonStyle: 'borderless', disabled: !loop.enabled || loop.state === 'leased' || loop.state === 'running' }}
                onPress={() => runFleetLoopNow(loop.loop_id)}
              />
              <Swift.Button
                label={loop.enabled ? 'Pause' : 'Resume'}
                swiftStyle={{ buttonStyle: 'borderless' }}
                onPress={() => setFleetLoopEnabled(loop.loop_id, !loop.enabled)}
              />
            </Swift.HStack>
          </Swift.VStack>
        )
      })}
    </NativeSection>
  )
}

function statusLabel(loop: FleetLoopRow) {
  if (!loop.enabled) return 'Paused'
  if (loop.state === 'running') return `Recovery agent running, attempt ${loop.run_number}`
  if (loop.state === 'leased') return `Checking now, attempt ${loop.run_number}`
  if (loop.state === 'failed') {
    return `Recovery failed ${loop.consecutive_failures} time${loop.consecutive_failures === 1 ? '' : 's'}, retry ${timeLabel(loop.next_run_at_ms)}`
  }
  if (loop.state === 'succeeded') return `Healthy, next check ${timeLabel(loop.next_run_at_ms)}`
  return `Waiting, next check ${timeLabel(loop.next_run_at_ms)}`
}

function timeLabel(timestamp: number) {
  if (timestamp <= Date.now()) return 'now'
  return clockTime(timestamp)
}
