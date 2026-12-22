// node measure.mjs BUNDLE.js RESULTS.json REPETITIONS name=FILE.exe [...]
// Only run the two headless bundles. Every native input is an executable,
// never a source file or a compiler invocation.
import { ok } from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { readFileSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { cpus } from 'node:os'
import { createHash } from 'node:crypto'
import { parseOutput, digest, compareStates } from './check-state.mjs'

// node measure.mjs --report RESULTS.json [...]
if (process.argv[2] === '--report') {
  ok(process.argv.length > 3, 'Supply at least one completed measurement file')
  for (const file of process.argv.slice(3)) report(JSON.parse(readFileSync(file, 'utf8')))
  process.exitCode = 0
} else {
  benchmark()
}

function benchmark() {
  const [script, output, repeats, ...binaries] = process.argv.slice(2)
  const runs = Number(repeats)
  ok(script && output && binaries.length && Number.isSafeInteger(runs) && runs > 0,
     'Pass a headless bundle, output JSON, positive repetition count and name=executable inputs')
  const paths = new Map([['node', [process.execPath, resolve(script)]]])
  for (const spec of binaries) {
    const i = spec.indexOf('=')
    const name = spec.slice(0, i)
    ok(i > 0 && !paths.has(name) && spec.length > i + 1, 'Expected unique name=executable')
    paths.set(name, [resolve(spec.slice(i + 1))])
  }
  const labels = [...paths.keys()]
  const samples = Object.fromEntries(labels.map(label => [label, []]))
  const hashes = Object.fromEntries([...paths].map(([label, args]) =>
    [label, createHash('sha256').update(readFileSync(args.at(-1))).digest('hex')]))
  const started = new Date().toISOString()
  // The busy percentage includes this process and all other programs.
  // Keep every sample so outside activity can be inspected afterwards.
  function cpuTotals() {
    let total = 0, idle = 0
    for (const {times} of cpus()) {
      total += times.user + times.nice + times.sys + times.idle + times.irq
      idle += times.idle
    }
    return {total, idle}
  }
  let expected
  function execute(label, round) {
    const [file, ...args] = paths.get(label)
    const before = cpuTotals()
    const start = performance.now()
    const result = execFileSync(file, args, {
      encoding: 'utf8', windowsHide: true, timeout: 1_800_000, maxBuffer: 64 * 1024 * 1024,
    })
    const wallMs = Math.round(performance.now() - start)
    const after = cpuTotals()
    const cpuBusyPct = Math.round(1000 * (1 - (after.idle - before.idle) /
      Math.max(after.total - before.total, 1))) / 10
    const actual = parseOutput(result, label)
    const {metrics} = actual
    expected ??= actual
    compareStates(actual, expected, `${label} round ${round}`)
    if (!round) return
    const phaseMs = Object.values(metrics).reduce((a, b) => a + b, 0)
    samples[label].push({...metrics, phaseMs, wallMs, cpuBusyPct})
    console.log(`round ${round}  ${label}  ${phaseMs} ms measured  ${wallMs} ms wall`)
  }
  // One discarded run per command. Rotate the first command across rounds.
  for (const label of labels) execute(label, 0)
  for (let i = 0; i < runs; ++i) {
    for (let j = 0; j < labels.length; ++j) execute(labels[(i + j) % labels.length], i + 1)
  }
  const medians = Object.fromEntries(labels.map(label => {
    const series = samples[label]
    return [label, Object.fromEntries(Object.keys(series[0]).map(k => [k, median(series.map(row => row[k]))]))]
  }))
  const summary = {started, finished: new Date().toISOString(), node: process.version,
    cpu: cpus()[0]?.model, logicalCpus: cpus().length,
    reference: digest(expected.states), stateBytes: Buffer.byteLength(expected.serialized),
    checks: (runs + 1) * labels.length, labels, hashes, runs, medians, samples}
  writeFileSync(output, JSON.stringify(summary, null, 2) + '\n')
  console.log(medians)
}

function median(values) {
  const sorted = [...values].sort((a, b) => a - b)
  const middle = Math.floor(values.length / 2)
  return values.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2
}

// Use the per-run total, including when a phase median is an average
// between two observations. Keep within-round ratios separate from it.
function report(data) {
  const {started, runs, checks, labels, samples, medians, reference} = data
  ok(labels[0] === 'node' && checks === (runs + 1) * labels.length)
  const scene = 'frames60' in medians.node
  const phases = ['generated', 'construction', 'production']
  const headings = ['Generation', 'Construction', 'Production']
  if (scene) {
    phases.push('firstDraw', 'frames60')
    headings.push('First draw', '60 frames')
  }
  const format = n => n.toLocaleString('en-US', {maximumFractionDigits: 1})
  const ratio = n => n.toFixed(2) + '×'
  const metrics = [...phases, 'phaseMs', 'wallMs']
  console.log('### ' + (scene ? 'Scene' : 'Village') + ' on ' + started)
  console.log()
  console.log(['| Runtime', ...headings, 'Timed total', 'Wall', 'Total range', 'Total ÷ Node', 'Paired range', 'CPU busy |'].join(' | '))
  console.log('| --- |' + ' ---: |'.repeat(metrics.length + 4))
  for (const name of labels) {
    const rows = samples[name]
    ok(rows.length === runs)
    const totals = rows.map(r => r.phaseMs)
    for (const r of rows) {
      ok(r.phaseMs === phases.reduce((a, k) => a + r[k], 0))
    }
    const pairs = totals.map((ms, i) => ms / samples.node[i].phaseMs)
    const values = metrics.map(k => {
      const ms = median(rows.map(r => r[k]))
      ok(ms === medians[name][k])
      return format(ms)
    })
    const spread = format(Math.min(...totals)) + '–' + format(Math.max(...totals))
    const relative = ratio(medians[name].phaseMs / medians.node.phaseMs)
    const paired = ratio(Math.min(...pairs)) + '–' + ratio(Math.max(...pairs))
    console.log(['| ' + name, ...values, spread, relative, paired,
      format(medians[name].cpuBusyPct) + '% |'].join(' | '))
  }
  console.log()
  console.log(`Times in milliseconds across ${runs} rounds. All ${checks} state checks passed. State SHA-256 ${reference}.`)
  console.log()
}
