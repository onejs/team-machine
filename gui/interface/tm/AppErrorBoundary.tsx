import { Component, type ErrorInfo, type ReactNode } from 'react'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import { reloadWindow } from '../platform/reloadWindow'
import { AppErrorBoundaryView } from './AppErrorBoundaryView'
import { formatCaughtError } from './errorBoundaryFormat'

// app-level error boundary. catches render throws under the root providers so a
// transient screen bug stays recoverable and keeps the full error details visible.
type State = {
  hasError: boolean
  error: unknown
  componentStack: string | null
}

const INITIAL_STATE: State = {
  hasError: false,
  error: null,
  componentStack: null,
}

export class AppErrorBoundary extends Component<{ children: ReactNode }, State> {
  state: State = INITIAL_STATE

  static getDerivedStateFromError(error: unknown): State {
    return { hasError: true, error, componentStack: null }
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    const componentStack = info?.componentStack?.trim() || null
    if (componentStack) this.setState({ componentStack })
    const details = formatCaughtError(error, componentStack)
    recordDiagnosticEvent('react.render_error', {
      message: details.summary,
      stack: details.stack ?? undefined,
      componentStack: details.componentStack ?? undefined,
    })
    console.error('[team-machine] render crashed:', details.fullText)
  }

  reset = () => this.setState(INITIAL_STATE)

  reload = () => {
    if (reloadWindow() === false) this.reset()
  }

  render() {
    if (!this.state.hasError) return this.props.children
    const details = formatCaughtError(this.state.error, this.state.componentStack)
    return (
      <AppErrorBoundaryView
        details={details}
        onReset={this.reset}
        onReload={this.reload}
      />
    )
  }
}
