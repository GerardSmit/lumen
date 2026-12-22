// Generate a separate, untimed correctness test. Only the benchmark entry is
// instrumented. Keep the game sources and the two timed files byte-for-byte.
import { readFileSync, writeFileSync } from 'node:fs'
import { deepStrictEqual, ok } from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { resolve } from 'node:path'
import { parseOutput, compareStates } from './check-state.mjs'

const [mode, ...files] = process.argv.slice(2)

// Run in the diagnostic bundle after the final update. The two ordinary
// state lines can agree even if an absent property has become undefined,
// an array hole has become null or a shared point has become two copies.
// Preorder numbers identify locations without building the entire path
// to every tile. Keep the extra output separate from the timed bundles.
function graphDetails(states) {
  const seen = new Map()
  const extra = []
  let visits = 0, arrays = 0, records = 0
  function visit(value, parent, key) {
    const position = visits++
    if (value === void 0) {
      extra.push([position, parent, key, 'undefined'])
      return
    }
    if (value === null) return
    if (typeof value === 'number') {
      if (!Number.isFinite(value)) extra.push([position, String(value)])
      else if (value === 0 && 1 / value === -Infinity) extra.push([position, '-0'])
      return
    }
    if (typeof value === 'string' || typeof value === 'boolean') return
    if (typeof value !== 'object') throw Error('Unsupported state value')
    if (seen.has(value)) {
      extra.push([position, 'alias', seen.get(value)])
      return
    }
    seen.set(value, position)
    if (Object.getOwnPropertySymbols(value).length) throw Error('Symbol in game state')
    if (Array.isArray(value)) {
      arrays++
      let present = 0
      for (let i = 0; i < value.length; i++) {
        if (Object.hasOwn(value, i)) {
          present++
          visit(value[i], position, i)
        } else extra.push([visits++, position, i, 'hole'])
      }
      if (present !== Object.keys(value).length) throw Error('Named array field in game state')
      return
    }
    if (value instanceof Map || value instanceof Set) throw Error('Collection in game state')
    records++
    const keys = Object.keys(value)
    if (keys.length !== Object.getOwnPropertyNames(value).length) throw Error('Hidden field in game state')
    for (let i = 0; i < keys.length; i++) visit(value[keys[i]], position, keys[i])
  }
  visit(states, -1, '')
  return { visits, arrays, records, extra }
}

function generate(input, output) {
  ok(input && output && resolve(input) !== resolve(output), 'Provide different input and output files')
  const src = readFileSync(input, 'utf8')
  const at = src.lastIndexOf('// <stdin>')
  ok(at > 0, 'Expected esbuild benchmark entry')
  let entry = src.slice(at)
  const scene = entry.includes('metrics.firstDraw')
  function after(line, code) {
    const pieces = entry.split(line)
    ok(pieces.length === 2, 'Expected one ' + line)
    entry = pieces.join(line + '\n  ' + code)
  }
  after('var generated = Date.now() - start;', 'console.log(JSON.stringify(game.state));')
  after('game.click();', 'console.log(JSON.stringify(game.state));')
  after('run(g, 50);', '  console.log(JSON.stringify(g.state));')
  after('run(g, n);', '  console.log(JSON.stringify(g.state));')
  if (scene) {
    const dump = 'console.log(JSON.stringify([village2.state, { entities, calls }]));'
    after('metrics.firstDraw = Date.now() - init;', dump)
    after('frames2(10);', dump)
    after('frames2(60);', dump)
  }
  const metrics = 'console.log(JSON.stringify(metrics));'
  // Top-level typed lookup tables lie outside game.state. The scene uses
  // them for colors and terrain, and engine totals cannot detect bad bytes.
  let tables = ''
  if (scene) {
    const names = [...src.slice(0, at).matchAll(/^  var ([$\w]+) = \w+Array\.from\(\{\s*length:/gm)].map(m => m[1])
    ok(names.length > 0, 'No top-level typed lookup tables found in this bundle')
    const snapshots = names.map(name =>
      '[' + JSON.stringify(name) + ', ' + name + '.length, Array.from(new Uint8Array(' +
      name + '.buffer, ' + name + '.byteOffset, ' + name + '.byteLength))]')
    tables = 'console.log(JSON.stringify([' + snapshots.join(', ') + ']));\n  '
  }
  ok(entry.split(metrics).length === 2, 'Expected one metrics record')
  entry = entry.replace(metrics, () =>
    tables + graphDetails.toString() + '\n  console.log(JSON.stringify(graphDetails(states)));\n  ' + metrics)
  writeFileSync(output, src.slice(0, at) + entry, {flag: 'wx'})
}

function compare(baseline, reference, ...candidates) {
  ok(baseline && reference && candidates.length, 'Pass original Node output, checkpoint Node output and candidates')
  const original = parseOutput(readFileSync(baseline, 'utf8'), baseline)
  const names = ['world', 'placement', 'construction50', 'construction350', 'production50', 'production350']
  if (original.states.length === 3) names.push('firstDraw', 'frame10', 'frame70', 'lookupTables')
  names.push('finalGraph')
  function read(path) {
    const lines = readFileSync(path, 'utf8').trimEnd().split(/\r?\n/)
    ok(lines.length === names.length + 2, 'Unexpected number of checkpoints in ' + path)
    compareStates(parseOutput(lines.splice(-2).join('\n'), path), original, path)
    return lines
  }
  const expected = read(reference)
  for (const candidate of candidates) {
    const lines = read(candidate)
    for (let i = 0; i < names.length; i++) {
      const label = candidate + ' ' + names[i]
      const actual = JSON.parse(lines[i]), wanted = JSON.parse(expected[i])
      if (names[i] === 'lookupTables') {
        const summary = v => v.map(([name, count, bytes]) =>
          [name, count, bytes.length, createHash('sha256').update(Buffer.from(bytes)).digest('hex')])
        deepStrictEqual(summary(actual), summary(wanted), label)
      }
      deepStrictEqual(actual, wanted, label)
      ok(lines[i] === expected[i], 'Different serialized state in ' + label)
    }
  }
  console.log(JSON.stringify(names.map((name, i) => ({
    name, bytes: Buffer.byteLength(expected[i]),
    sha256: createHash('sha256').update(expected[i]).digest('hex'),
  })), null, 2))
}
if (mode === 'make') generate(...files)
else if (mode === 'check') compare(...files)
else throw Error('Use make INPUT.js NEW.js or check NODE.out NODE-CHECKPOINTS.out NATIVE-CHECKPOINTS.out ...')
