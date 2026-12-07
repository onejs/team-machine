import { One, style } from 'one'
import * as UI from 'one/ui'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Linking } from '~/interface/platform/linking'
import { Alert } from '~/interface/platform/alert'
import {
  TeamMachineClient,
  type ApiMessengerAccount,
  type ApiMessengerOverview,
  type ApiTelegramSetup,
} from '~/features/tm/api'
import { activeCloudBootstrapMachineID } from '~/features/tm/cloud/cloudConnectionRuntime'
import { useCloudTransportStatus } from '~/features/tm/cloud/useCloudTransportStatus'
import { useTeamMachineConnection } from '~/features/tm/store'
import { useAgentCatalog } from '~/features/tm/useAgentCatalog'
import { useMachines } from '~/features/workspace/useWorkspace'
import { SettingsTextField } from '~/interface/tm/mobile/ConnectForm'
import { SettingsScreenChrome, isMacSettings } from './SettingsScreenChrome'
import { ChoiceRow, PressRow, Row, Section } from './SettingsScreenRows'
import { MOBILE_CONNECTION_DOT_SIZE } from '~/interface/tm/mobile/mobileVisualTokens'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { column, fill, lines, row, textSize } from '~/interface/layout'

const accountDot = style(column, {
  width: MOBILE_CONNECTION_DOT_SIZE,
  height: MOBILE_CONNECTION_DOT_SIZE,
  borderRadius: 999,
  backgroundColor: 'var(--color8)',
})
const connectedAccountDot = style(accountDot, { backgroundColor: 'var(--green10)' })
const errorAccountDot = style(accountDot, { backgroundColor: 'var(--red10)' })
const startingAccountDot = style(accountDot, { backgroundColor: 'var(--yellow10)' })

const telegramSettingsScreen = style(column, fill, { backgroundColor: isMacSettings ? 'transparent' : 'var(--color1)' })

const settingsSubtitle = style(textSize[4], { color: 'var(--color10)' })

const accountCopy = style(column, fill, { gap: 'var(--c-space-0-5)' })

const accountStatus = style(textSize[3], lines[2], { color: 'var(--color10)' })

const accountName = style(textSize[5], { color: 'var(--color12)', fontWeight: '600' })

const telegramNotice = style(textSize[3], lines[2], { color: 'var(--green10)', fontWeight: '600' })

const telegramSetupError = style(textSize[3], lines[4], { color: 'var(--red10)', fontWeight: '600' })

const removeAccountButton = style(row, {
  padding: 'var(--c-space-2) var(--c-space-2-5)',
  borderRadius: 'var(--c-radius-5)',
  backgroundColor: { active: 'var(--red3)' },
})

const removeLabel = style(textSize[3], { color: 'var(--red10)', fontWeight: '700' })

const setupInstructions = style(textSize[4], { color: 'var(--color10)', lineHeight: '20px' })

const setupCopy = style(column, fill, { gap: 'var(--c-space-2)' })

const setupDescription = style(textSize[3], { color: 'var(--color11)', lineHeight: '20px' })

const telegramConnectCommand = style(textSize[3], {
  userSelect: 'text',
  color: 'var(--color12)',
  fontFamily: 'var(--f-family-mono)',
  lineHeight: '20px',
})

const setupContent = style(column, fill)

type TargetOption = {
  id: string
  label: string
  subtitle: string
}

const EMPTY_OVERVIEW: ApiMessengerOverview = {
  configuredAccounts: [],
  pendingSetups: [],
  runtime: null,
}

export function TelegramSettingsScreen() {
  const conformanceScenario = useConformanceScenario()
  const connectionState = useTeamMachineConnection()
  const connection = connectionState.connection
  const cloudTransport = useCloudTransportStatus()
  const machines = useMachines()
  const machineId =
    cloudTransport.mode === 'edge'
      ? activeCloudBootstrapMachineID()
      : machines.rows.find((machine) => machine.role === 'self')?.machine_id
  const machine = machines.rows.find((candidate) => candidate.machine_id === machineId)
  const messengerOverview = machine?.messenger_overview ?? EMPTY_OVERVIEW
  const overview = useMemo(() => ({
    ...messengerOverview,
    configuredAccounts: messengerOverview.configuredAccounts.filter((account) => account.platform === 'telegram'),
  }), [messengerOverview])
  const nativeConformancePresentation = useRef<string | undefined>(undefined)
  useEffect(() => {
    if (
      conformanceScenario?.drive?.scenarioState !== 'settings-e10-remove-alert'
      || nativeConformancePresentation.current === conformanceScenario.id
    ) return
    nativeConformancePresentation.current = conformanceScenario.id
    Alert.alert(
      'Remove @conformance_bot?',
      'Telegram messages will stop routing to this Team Machine agent.',
      [{ text: 'Cancel', style: 'cancel' }, { text: 'Remove', style: 'destructive' }],
    )
  }, [conformanceScenario])
  const loading = !machine && machines.result?.type !== 'complete'
  const agentCatalog = useAgentCatalog(machineId, undefined)
  const client = useMemo(
    () =>
      new TeamMachineClient({
        baseUrl: connection.url,
        token: connection.token,
        pin: connection.pin,
      }),
    [connection.pin, connection.token, connection.url],
  )
  const [selectedTarget, setSelectedTarget] = useState<string>()
  const [botToken, setBotToken] = useState('')
  const [submittedSetup, setSubmittedSetup] = useState<ApiTelegramSetup | null>(null)
  const [adding, setAdding] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [removingId, setRemovingId] = useState<string | null>(null)
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  const activeSetup = submittedSetup ?? overview.pendingSetups[0] ?? null

  useEffect(() => {
    if (
      submittedSetup &&
      overview.pendingSetups.some((setup) => setup.id === submittedSetup.id)
    ) {
      setSubmittedSetup(null)
    }
  }, [overview.pendingSetups, submittedSetup])

  useEffect(() => {
    if (!activeSetup) return
    let stopped = false
    let timer: ReturnType<typeof setTimeout> | undefined
    let controller: AbortController | undefined
    const poll = async () => {
      controller = new AbortController()
      try {
        const result = await client.telegramSetup(activeSetup.id, {
          signal: controller.signal,
        })
        if (stopped) return
        if (result.state === 'connected' && result.account) {
          setNotice(`@${result.account.userName} is connected.`)
          setSubmittedSetup(null)
          setAdding(false)
          setError('')
          return
        }
        if (result.state === 'expired') {
          setSubmittedSetup(null)
          setAdding(true)
          setError('This Telegram setup expired. Start again with the bot token.')
          return
        }
        setError('')
      } catch (nextError) {
        if (stopped) return
        setError(nextError instanceof Error ? nextError.message : String(nextError))
      }
      if (!stopped) timer = setTimeout(poll, 3000)
    }
    timer = setTimeout(poll, 1000)
    return () => {
      stopped = true
      controller?.abort()
      if (timer) clearTimeout(timer)
    }
  }, [activeSetup?.id, client])

  const targets = useMemo<TargetOption[]>(
    () =>
      agentCatalog.catalog.agents.map((agent) => ({
        id: agent.id,
        label: agent.presentation.label,
        subtitle: agent.runtime.running
          ? 'Running now'
          : 'Connects when this agent is running',
      })),
    [agentCatalog.catalog.agents],
  )

  const target = selectedTarget === undefined
    ? targets[0]?.id
    : targets.find((option) => option.id === selectedTarget)?.id
  const token = botToken.trim()
  const canStartSetup = Boolean(token) && !submitting && connection.status === 'live' && cloudTransport.mode === 'daemon'

  const beginSetup = useCallback(async () => {
    if (!canStartSetup || !target) return
    setSubmitting(true)
    setError('')
    setNotice('')
    try {
      const setup = await client.startTelegramSetup({ botToken: token, session: target })
      setBotToken('')
      setSubmittedSetup(setup)
      setAdding(false)
    } catch (nextError) {
      setError(nextError instanceof Error ? nextError.message : String(nextError))
    }
    setSubmitting(false)
  }, [canStartSetup, client, target, token])

  const cancelSetup = useCallback(async () => {
    if (!activeSetup) return
    setError('')
    try {
      await client.cancelTelegramSetup(activeSetup.id)
      setSubmittedSetup(null)
      setAdding(overview.configuredAccounts.length === 0)
    } catch (nextError) {
      setError(nextError instanceof Error ? nextError.message : String(nextError))
    }
  }, [activeSetup, client, overview.configuredAccounts.length])

  const removeAccount = useCallback(
    (account: ApiMessengerAccount) => {
      Alert.alert(
        `Remove @${account.userName}?`,
        'Telegram messages will stop routing to this Team Machine agent.',
        [
          { text: 'Cancel', style: 'cancel' },
          {
            text: 'Remove',
            style: 'destructive',
            onPress: () => {
              setRemovingId(account.id)
              setError('')
              void client
                .removeMessengerAccount(account.id)
                .then(() => {
                  setNotice(`@${account.userName} was removed.`)
                })
                .catch((nextError) => {
                  setError(nextError instanceof Error ? nextError.message : String(nextError))
                })
                .finally(() => setRemovingId(null))
            },
          },
        ],
      )
    },
    [client],
  )

  const runtimeById = useMemo(
    () => new Map((overview.runtime?.accounts ?? []).map((account) => [account.id, account])),
    [overview.runtime?.accounts],
  )
  const showForm =
    !loading && !activeSetup && (adding || overview.configuredAccounts.length === 0)
  const visibleError = error || agentCatalog.error

  return (
    <div {...telegramSettingsScreen} data-testid="telegram-settings-screen">
      <SettingsScreenChrome detailTitle="Telegram">

          <Section
            title="Bots"
            footer="Each bot keeps a stable Telegram identity while Team Machine remains the session authority. Only replies beginning with @user are sent back to Telegram."
          >
            {loading ? (
              <Row>
                <span {...settingsSubtitle}>
                  Loading Telegram setup…
                </span>
              </Row>
            ) : overview.configuredAccounts.length > 0 ? (
              overview.configuredAccounts.map((account) => {
                const runtime = runtimeById.get(account.id)
                const connected = runtime?.state === 'connected'
                const status = connected
                  ? 'connected'
                  : runtime?.state === 'error'
                    ? runtime.error || 'error'
                    : overview.runtime
                      ? 'starting'
                      : 'configured'
                return (
                  <Row key={account.id}>
                    <div {...(connected ? connectedAccountDot : runtime?.state === 'error' ? errorAccountDot : overview.runtime ? startingAccountDot : accountDot)} />
                    <div {...accountCopy}>
                      <span {...accountName}>
                        @{account.userName}
                      </span>
                      <span {...accountStatus}>
                        {`${account.session}, ${status}`}
                      </span>
                    </div>
                    <UI.Button
                      {...removeAccountButton}
                      data-testid={`telegram-remove-${account.id}`}
                      onClick={() => removeAccount(account)}
                      disabled={Boolean(removingId)}
                      aria-label={`Remove @${account.userName}`}
                      style={{ opacity: removingId === account.id ? 0.5 : 1 }}
                    >
                      <span {...removeLabel}>
                        Remove
                      </span>
                    </UI.Button>
                  </Row>
                )
              })
            ) : (
              <Row>
                <span {...setupInstructions}>
                  No Telegram bots are connected yet.
                </span>
              </Row>
            )}
            {!loading && overview.configuredAccounts.length > 0 && !activeSetup ? (
              <PressRow
                testID="telegram-add-another"
                label={adding ? 'Hide setup' : 'Add another bot'}
                onPress={() => {
                  setAdding((current) => !current)
                  setError('')
                  setNotice('')
                }}
              />
            ) : null}
          </Section>

          {activeSetup ? (
            <Section
              title="Connect the group"
              footer="This one-time command expires after 15 minutes. The sender and group become the private allowlist for this bot."
            >
              <Row>
                <div {...setupCopy}>
                  <span {...accountName}>
                    @{activeSetup.userName}
                  </span>
                  <span {...setupDescription}>
                    Add this bot to your private Telegram group, then send the command below in that group.
                  </span>
                  <span {...telegramConnectCommand} data-testid="telegram-connect-command">
                    {activeSetup.command}
                  </span>
                </div>
              </Row>
              <PressRow
                testID="telegram-copy-command"
                label="Copy connect command"
                onPress={() => {
                  void One.Clipboard.setString(activeSetup.command).catch((nextError) => {
                    Alert.alert('Copy failed', nextError instanceof Error ? nextError.message : String(nextError))
                  })
                }}
              />
              <PressRow
                testID="telegram-open-bot"
                label="Open bot in Telegram"
                onPress={() => {
                  void Linking.open(`https://t.me/${activeSetup.userName}`).catch((nextError) => {
                    Alert.alert('Could not open Telegram', nextError instanceof Error ? nextError.message : String(nextError))
                  })
                }}
              />
              <PressRow testID="telegram-cancel-setup" label="Cancel setup" danger onPress={() => void cancelSetup()} />
            </Section>
          ) : null}

          {showForm ? (
            <>
              <Section
                title="Create a bot"
                footer={
                  cloudTransport.mode === 'daemon'
                    ? 'Telegram requires bot creation through BotFather. The token is sent directly to this daemon and is never placed in cloud sync.'
                    : 'Connect directly to the Team Machine daemon before entering a bot token. Telegram setup never sends bot tokens through cloud sync.'
                }
              >
                <PressRow
                  testID="telegram-open-botfather"
                  label="Open BotFather"
                  onPress={() => {
                    void Linking.open('https://t.me/BotFather').catch((nextError) => {
                      Alert.alert('Could not open BotFather', nextError instanceof Error ? nextError.message : String(nextError))
                    })
                  }}
                />
                <Row>
                  <div {...setupContent}>
                    <SettingsTextField
                      testID="telegram-token-input"
                      label="Bot token"
                      value={botToken}
                      onValueChange={setBotToken}
                      placeholder="123456789:bot-token"
                      type="password"
                      autoCapitalize="none"
                      autoComplete="off"
                      enterKeyHint="done"
                      onSubmit={() => void beginSetup()}
                    />
                  </div>
                </Row>
              </Section>

              <Section
                title="Choose an agent"
                footer="The bot follows this stable identity when Team Machine replaces its underlying session."
              >
                {targets.length > 0 ? (
                  targets.map((option) => (
                    <ChoiceRow
                      key={option.id}
                      testID={`telegram-target-${option.id}`}
                      title={option.label}
                      subtitle={option.subtitle}
                      selected={target === option.id}
                      onPress={() => setSelectedTarget(option.id)}
                    />
                  ))
                ) : (
                  <Row>
                    <span {...setupInstructions}>
                      No agents configured yet.
                    </span>
                  </Row>
                )}
              </Section>

              <Section title="Verify">
                <PressRow
                  testID="telegram-start-setup"
                  label={submitting ? 'Checking bot token…' : 'Continue'}
                  disabled={!canStartSetup || !target}
                  onPress={() => void beginSetup()}
                />
              </Section>
            </>
          ) : null}

          {notice ? (
            <Section>
              <Row>
                <span {...telegramNotice}>
                  {notice}
                </span>
              </Row>
            </Section>
          ) : null}
          {visibleError ? (
            <Section>
              <Row>
                <span {...telegramSetupError} data-testid="telegram-setup-error">
                  {visibleError}
                </span>
              </Row>
            </Section>
          ) : null}
      </SettingsScreenChrome>
    </div>
  )
}
