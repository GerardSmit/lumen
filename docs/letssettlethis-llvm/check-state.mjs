// node check-state.mjs <node-output> <standalone-output> [...]
// Each input is the complete two-line stdout of tools/lumen-bench.mjs's bundle.
import { deepStrictEqual, ok } from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createHash } from 'node:crypto'
import { pathToFileURL } from 'node:url'

export function parseOutput(stdout, path) {
  const lines = stdout.trim().split(/\r?\n/)
  ok(lines.length === 2, `${path} should contain metrics and states`)
  const [metrics, states] = lines.map(line => JSON.parse(line))
  ok(Array.isArray(states) && [2, 3].includes(states.length))
  const names = ['generated', 'construction', 'production']
  if (states.length === 3) {
    names.push('firstDraw', 'frames60')
    for (const key of ['entities', 'calls']) ok(Number.isSafeInteger(states[2][key]))
  }
  for (const name of names) ok(Number.isFinite(metrics[name]) && metrics[name] >= 0, `invalid ${name} in ${path}`)
  for (const state of states.slice(0, 2)) ok(state && typeof state === 'object' && state.world)
  return {states, serialized: lines[1], metrics: Object.fromEntries(names.map(name => [name, metrics[name]]))}
}

export function digest(states) {
  return createHash('sha256').update(JSON.stringify(states)).digest('hex')
}

export function compareStates(actual, expected, label) {
  deepStrictEqual(actual.states, expected.states, `state mismatch in ${label}`)
  ok(actual.serialized === expected.serialized,
     `state serialization differs in ${label} despite equal decoded game states`)
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [reference, ...outputs] = process.argv.slice(2)
  ok(reference && outputs.length, 'Pass the reference output followed by one or more standalone outputs')
  const read = path => parseOutput(readFileSync(path, 'utf8'), path)
  const expected = read(reference)
  for (const path of outputs) {
    compareStates(read(path), expected, path)
    console.log(`Matched ${path}`)
  }
  console.log('Reference SHA-256', digest(expected.states))
  if (expected.states.length === 3) console.log(expected.states[2])
}
