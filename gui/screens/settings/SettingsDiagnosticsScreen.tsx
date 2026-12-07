import { One, style, systemColor } from 'one'
import * as UI from 'one/ui'
import { useTeamMachineDaemonVersion } from '~/features/tm/store'
import { oneV3Diagnostics } from '~/features/tm/oneV3Diagnostics'
import { performanceRecordingAvailable, setPerformanceRecording, usePerformanceRecording } from '~/features/tm/rollingProfiler'
import { showToast } from '~/interface/platform/toast'
import { InfoRow, PressRow, Row, Section } from './SettingsScreenRows'
import { column, fill } from '~/interface/layout'
import { SettingsScreenChrome, isMacSettings } from './SettingsScreenChrome'

const diagnosticsScreen = style(column, fill, { backgroundColor: isMacSettings ? 'transparent' : 'var(--color1)' })
const recordingLabel = style(fill, { fontSize: 17, lineHeight: '22px', color: systemColor.label })

export function SettingsDiagnosticsScreen() {
  const daemonVersion = useTeamMachineDaemonVersion()
  const diagnostics = oneV3Diagnostics
  const recordingPerformance = usePerformanceRecording()

  const otaSource = One.Updates.isEnabled
    ? One.Updates.isEmbeddedLaunch ? 'embedded' : 'OTA'
    : 'disabled'
  const otaRuntime = One.Updates.runtimeVersion
  const otaUpdateId = One.Updates.updateId ? One.Updates.updateId.slice(0, 8) : 'none'
  const bundleCommit =
    ((One.Updates.manifest?.metadata.gitCommit as string | undefined) ?? '').slice(0, 7) ||
    (One.Updates.isEmbeddedLaunch ? 'embedded' : '—')
  const bundleBuiltAt = One.Updates.createdAt?.getTime() ? One.Updates.createdAt.toLocaleString() : '—'
  const appVersion = One.AppInfo.version ?? '—'
  const buildNumber = One.AppInfo.build ?? '—'

  return (
    <div {...diagnosticsScreen} data-testid="diagnostics-screen">
      <SettingsScreenChrome detailTitle="Diagnostics">

          <Section testID="diagnostics-build-section" title="This build">
            <InfoRow label="App version" value={`${appVersion} (${buildNumber})`} />
            <InfoRow label="Bundle source" value={otaRuntime ? `${otaSource}, runtime ${otaRuntime}` : otaSource} />
            <InfoRow label="Update ID" value={otaUpdateId} />
            <InfoRow label="Bundle commit" value={bundleCommit} />
            <InfoRow label="Bundle built" value={bundleBuiltAt} />
            <InfoRow label="Daemon" value={daemonVersion ?? 'not connected'} />
          </Section>
          {performanceRecordingAvailable ? (
            <Section footer="Send frame timings and stall traces to your connected machine while the app is open.">
              <Row>
                <span {...recordingLabel}>Record performance</span>
                <UI.Switch.Root
                  aria-label="Record performance"
                  checked={recordingPerformance}
                  onCheckedChange={setPerformanceRecording}
                >
                  <UI.Switch.Thumb />
                </UI.Switch.Root>
              </Row>
            </Section>
          ) : null}
          {diagnostics ? (
            <Section>
              <PressRow
                testID="diagnostics-mark-moment"
                label="Mark this moment"
                onPress={() => {
                  if (diagnostics.mark()) showToast('Moment marked')
                }}
              />
            </Section>
          ) : null}
      </SettingsScreenChrome>
    </div>
  )
}
