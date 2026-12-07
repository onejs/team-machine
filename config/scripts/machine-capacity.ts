import { defineScript } from 'team-machine'

type LaunchState = {
  machine: string
  placement: 'pool' | 'last_resort' | 'explicit' | 'excluded'
  online: boolean
  idle_cores: number | null
  shells: Record<string, { accepted: true; seats: number | null } | { accepted: false; reason: string }>
}

export default defineScript({
  description: 'Report idle cores and open launch seats',
  arguments: {
    type: 'object',
    additionalProperties: false,
    properties: {
      explain: { type: 'string', enum: ['true', 'false'] },
      remote_shell: { type: 'string', enum: ['true', 'false'] },
    },
  },
  async run(ctx, { args }) {
    const scope = args.remote_shell === 'true' ? 'remote' : 'local'
    const child = Bun.spawn(['tm', 'machine', 'list', '--launch-state', scope, '--json'], {
      cwd: ctx.cwd,
      stdout: 'pipe',
      stderr: 'inherit',
    })
    const output = await new Response(child.stdout).text()
    if (await child.exited) throw new Error('could not read machine launch state')
    const machines: LaunchState[] = JSON.parse(output)
    const open = []
    const unplaced = []
    const blocked = []
    for (const row of machines) {
      const { machine, placement, idle_cores } = row
      const idle = idle_cores === null ? null : Math.round(idle_cores * 10) / 10
      if (placement === 'excluded' && row.online && idle !== null)
        unplaced.push({ machine, idle_cores: idle })
      const chosen = Object.values(row.shells)
      const admitted = chosen.filter(verdict => verdict.accepted)
        .sort((a, b) => (b.seats ?? Infinity) - (a.seats ?? Infinity))[0]
      let reason
      switch (placement) {
        case 'excluded': reason = 'excluded by machine policy'; break
        case 'explicit': reason = 'machine policy requires --machine'; break
        case 'last_resort': reason = 'last-resort placement takes overflow only when no pool machine is eligible'; break
      }
      if (!reason && !admitted) {
        const first = chosen[0]
        reason = first && !first.accepted ? first.reason : 'no remote shell is configured'
      }
      if (!reason && idle === null) reason = 'CPU idle sample is unavailable'
      if (reason) blocked.push({ machine, reason })
      else if (admitted && idle !== null) open.push({ machine, idle_cores: idle, seats: admitted.seats })
    }
    open.sort((a, b) => b.idle_cores - a.idle_cores)
    blocked.sort((a, b) => a.machine.localeCompare(b.machine))
    return args.explain === 'true' ? { open, unplaced, blocked } : open
  },
})
