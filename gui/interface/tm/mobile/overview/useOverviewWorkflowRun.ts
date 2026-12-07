import { One } from 'one'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Alert } from '~/interface/platform/alert'
import { useTeamMachineCommands } from '~/features/tm/store'
import { useWorkflowCatalog } from '~/features/tm/useWorkflowCatalog'
import type { SessionRow } from '~/features/tm/zeroSchema'
import type { MobileComposerWorkflowMenu } from '../../MobileComposer'

// the composer's workflow menu for whichever session the overview is targeting,
// plus the run it started. only one run is tracked at a time, on purpose: the
// menu disables itself while one is in flight, so a second start cannot orphan
// the poll that reports the first one's result.
export function useOverviewWorkflowRun({
  connectionStatus,
  projectId,
  selfMachineId,
  session,
}: {
  connectionStatus: string
  projectId?: string
  selfMachineId: string | undefined
  session: SessionRow | undefined
}) {
  const commands = useTeamMachineCommands()
  const hasSession = !!session
  const workflowCatalog = useWorkflowCatalog(
    hasSession,
    session?.machine_id ?? selfMachineId,
    projectId
  )
  const [activeWorkflowRun, setActiveWorkflowRun] = useState<{
    runId: string
    title: string
    sessionId: string
  }>()

  useEffect(() => {
    if (!activeWorkflowRun) return
    const targetSessionId = activeWorkflowRun.sessionId
    let current = true
    let timer: ReturnType<typeof setTimeout> | undefined
    // the try wraps only the call that can throw. The React Compiler cannot lower a
    // conditional, logical, or optional-chaining expression inside a try block, and a
    // single one of those here bails the entire caller out of memoization.
    const poll = async () => {
      let run: Awaited<ReturnType<typeof commands.getWorkflowRun>> | undefined
      try {
        run = await commands.getWorkflowRun(targetSessionId, activeWorkflowRun.runId)
      } catch (error) {
        if (!current) return
        setActiveWorkflowRun(undefined)
        Alert.alert(
          'Workflow status unavailable',
          error instanceof Error ? error.message : String(error)
        )
        return
      }
      if (!current || !run) return
      if (run.status === 'queued' || run.status === 'running') {
        timer = setTimeout(poll, 1500)
        return
      }
      setActiveWorkflowRun(undefined)
      if (run.status === 'succeeded') {
        const commits = run.commit_shas.map((sha) => sha.slice(0, 10)).join(', ')
        Alert.alert(
          'Workflow complete',
          commits ? `${activeWorkflowRun.title}\nCommitted ${commits}` : activeWorkflowRun.title
        )
      } else {
        Alert.alert('Workflow failed', run.error || `${activeWorkflowRun.title} did not complete.`)
      }
    }
    timer = setTimeout(poll, 1000)
    return () => {
      current = false
      if (timer) clearTimeout(timer)
    }
  }, [
    activeWorkflowRun?.runId,
    activeWorkflowRun?.sessionId,
    activeWorkflowRun?.title,
    commands.getWorkflowRun,
  ])

  const workflowMenu = useMemo<MobileComposerWorkflowMenu | undefined>(() => {
    if (!hasSession) return undefined
    const workflows = workflowCatalog.catalog.workflows.filter((workflow) =>
      workflow.menu_surfaces.includes('session')
    )
    if (workflowCatalog.loading) {
      return { items: [{ id: '__loading', title: 'Loading…', disabled: true }] }
    }
    if (workflowCatalog.error) {
      return {
        items: [
          {
            id: '__error',
            title: 'Unavailable',
            subtitle: workflowCatalog.error,
            disabled: true,
          },
        ],
      }
    }
    if (!workflows.length) {
      return { items: [{ id: '__empty', title: 'No workflows configured', disabled: true }] }
    }
    return {
      items: workflows.map((workflow) => ({
        id: workflow.id,
        title: workflow.title,
        subtitle: workflow.description ?? undefined,
        disabled: !!activeWorkflowRun || connectionStatus !== 'live',
      })),
    }
  }, [activeWorkflowRun, connectionStatus, hasSession, workflowCatalog])

  const handleWorkflowSelect = useCallback(
    async (workflowId: string, targetSessionId: string, text: string) => {
      const workflow = workflowCatalog.catalog.workflows.find(
        (candidate) => candidate.id === workflowId
      )
      if (!workflow || activeWorkflowRun) return
      void One.Haptics.selection()
      // payload built before the try: a conditional spread inside a try block bails
      // the whole caller out of React Compiler memoization.
      const request = {
        workflow_id: workflow.id,
        definition_revision: workflow.definition_revision,
        ...(workflow.composer_text && text.trim() ? { composer_text: text } : null),
        args: {},
      }
      try {
        const run = await commands.startWorkflow(targetSessionId, request)
        setActiveWorkflowRun({ runId: run.run_id, title: workflow.title, sessionId: targetSessionId })
        Alert.alert('Workflow started', workflow.title)
      } catch (error) {
        void One.Haptics.impact('soft')
        Alert.alert(
          'Could not start workflow',
          error instanceof Error ? error.message : String(error)
        )
      }
    },
    [activeWorkflowRun, commands, workflowCatalog.catalog.workflows]
  )

  return { workflowMenu, handleWorkflowSelect }
}
