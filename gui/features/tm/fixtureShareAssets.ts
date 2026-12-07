import { fixtureModelUrl } from './fixtureModel'

export const FRAME_CHART_DIMENSIONS = { width: 420, height: 172 }

export const FRAME_CHART =
  'data:image/png;base64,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'

export function fixtureTextUrl(mime: string, content: string) {
  return `data:${mime};charset=utf-8,${encodeURIComponent(content)}`
}

export const fixtureReadmeUrl = fixtureTextUrl('text/markdown', `# Team Machine demo

Replay a saved session to compare frame timings across two fleet sizes.

| Scenario | Sessions | Median frame |
| --- | ---: | ---: |
| Baseline | 40 | 12 ms |
| Fleet | 200 | 16 ms |

Run the replay with the supplied sample:

\`\`\`sh
bun run replay.ts
\`\`\`
`)

const replayUrl = fixtureTextUrl('text/typescript', `const frames = [12, 16, 15, 11, 14]
const sorted = frames.toSorted((left, right) => left - right)
const median = sorted[Math.floor(sorted.length / 2)]
console.log(\`Median frame: \${median} ms\`)
`)

const benchmarkUrl = fixtureTextUrl('text/html', `<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Benchmark runs</title>
<style>
  :root { color-scheme: light dark; font: 16px system-ui, sans-serif; }
  main { margin: 2rem auto; padding: 0 1rem; max-width: 32rem; }
  label, output { display: block; margin: 1rem 0; }
  select { font: inherit; padding: .4rem; }
</style>
<main>
  <h1>Benchmark runs</h1>
  <label for="run">Run</label>
  <select id="run">
    <option value="12">40 sessions</option>
    <option value="16">200 sessions</option>
  </select>
  <output id="median" for="run">Median frame: 12 ms</output>
</main>
<script>
  const run = document.getElementById('run');
  const median = document.getElementById('median');
  run.addEventListener('change', () => {
    median.textContent = 'Median frame: ' + run.value + ' ms';
  });
</script>
</html>`)

export const fixtureSampleFiles = {
  replay: { title: 'replay.ts', mime: 'text/typescript', viewUrl: replayUrl },
  chart: { title: 'frame-times.png', mime: 'image/png', get viewUrl() { return FRAME_CHART } },
  'benchmark-html': { title: 'benchmark.html', mime: 'text/html', viewUrl: benchmarkUrl },
  model: { title: 'workspace.glb', mime: 'model/gltf-binary', get viewUrl() { return fixtureModelUrl() } },
} as const

export const fixtureLogUrl = fixtureTextUrl('text/plain', '12:03:20  replay started\n12:03:21  200 sessions loaded\n')

