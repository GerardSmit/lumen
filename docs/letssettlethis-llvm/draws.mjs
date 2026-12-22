// Untimed inspection of the commands sent to the benchmark's engine stub.
// Keep JSON arguments and actual texture and uniform bytes in call order.
// Buffer contents must be copied at the moment of use. Later frames reuse
// the same backing store.
import { readFileSync, writeFileSync, createReadStream } from 'node:fs'
import { createInterface } from 'node:readline'
import { createHash } from 'node:crypto'
import { ok } from 'node:assert/strict'
import { parseOutput, compareStates } from './check-state.mjs'

function observed(name) {
  return (...args) => {
    record()
    const slot = name === 'texture' ? 3 : name === 'uniforms' ? 0 : -1
    if (slot < 0) {
      console.log('@' + JSON.stringify([name, args]))
      return
    }
    const block = args[slot]
    const bytes = new Uint8Array(block.buffer, block.byteOffset, block.byteLength)
    args[slot] = { bytes: bytes.length }
    console.log('@' + JSON.stringify([name, args]))
    for (let i = 0; i < bytes.length; i += 8192) {
      console.log('@' + JSON.stringify([name + '.bytes', i, Array.from(bytes.subarray(i, i + 8192))]))
    }
  }
}

function generate(input, output) {
  const src = readFileSync(input, 'utf8')
  const at = src.lastIndexOf('// <stdin>')
  ok(at > 0, 'Expected esbuild benchmark entry')
  let entry = src.slice(at)
  const replace = (match, target) => {
    const pieces = entry.split(match)
    ok(pieces.length === 2, 'Expected one ' + match)
    entry = pieces.join(target)
  }
  replace('var engine = {', observed.toString() + '\n  var engine = {')
  replace('spawn: () => ++entities', 'spawn: () => { console.log(\'@["spawn",[]]\'); return ++entities; }')
  replace('worldEffect: () => ({ visible: record, uniforms: record })',
    'worldEffect: (...args) => { console.log("@" + JSON.stringify(["worldEffect", args])); ' +
    'return { visible: observed("effect.visible"), uniforms: observed("uniforms") }; }')
  for (const name of ['destroy', 'visible', 'move', 'camera', 'texture', 'layers', 'frame',
    'flip', 'animate', 'stopAnimation', 'sun', 'lights']) {
    replace(name + ': record', name + ': observed("' + name + '")')
  }
  ok(!entry.includes(': record'), 'Additional engine hooks need instrumentation')
  writeFileSync(output, src.slice(0, at) + entry, { flag: 'wx' })
}

async function *events(path, original, summary) {
  const tail = [], sha = createHash('sha256')
  const input = createReadStream(path, {encoding: 'utf8'})
  let pending = 0, payload = ''
  for await (const line of createInterface({input, crlfDelay: Infinity})) {
    if (!line.startsWith('@')) {
      tail.push(line)
      continue
    }
    const [name, args, block] = JSON.parse(line.slice(1))
    if (block) {
      ok(name === payload + '.bytes' && args + block.length <= pending && args === summary.position)
      summary.position += block.length
      summary.bytes += block.length
    } else {
      ok(summary.position === pending, 'Missing bytes for ' + payload)
      payload = name
      summary.position = 0
      pending = name === 'texture' ? args[3].bytes : name === 'uniforms' ? args[0].bytes : 0
      summary.commands++
      summary.counts[name] = (summary.counts[name] || 0) + 1
    }
    sha.update(line + '\n')
    yield {line, name}
  }
  ok(summary.position === pending && summary.bytes > 0)
  delete summary.position
  compareStates(parseOutput(tail.join('\n'), path), original, path)
  const {entities, calls} = original.states[2]
  ok(summary.counts.spawn === entities && summary.commands === calls + entities + summary.counts.worldEffect)
  summary.sha256 = sha.digest('hex')
}

async function compare(base, ref, candidate) {
  const state = parseOutput(readFileSync(base, 'utf8'), base)
  const empty = () => ({commands: 0, counts: {}, bytes: 0, position: 0})
  const node = empty(), lumen = empty(), differences = {}, examples = []
  const a = events(ref, state, node), b = events(candidate, state, lumen)
  let lines = 0
  for (;;) {
    const [{value: x}, {value: y}] = await Promise.all([a.next(), b.next()])
    if (!x && !y) break
    lines++
    if (x?.line === y?.line) continue
    const name = x?.name === y?.name ? x.name : 'order'
    differences[name] = (differences[name] || 0) + 1
    if (differences[name] > 3 || examples.length === 20) continue
    const left = x?.line || '', right = y?.line || ''
    let pos = 0
    while (left[pos] === right[pos]) pos++
    const near = line => line.slice(Math.max(0, pos - 50), pos + 80)
    examples.push({name, line: lines, command: node.commands, pos, node: near(left), lumen: near(right)})
  }
  console.log(JSON.stringify({lines, node, lumen, differences, examples}, null, 2))
  if (Object.keys(differences).length) process.exitCode = 1
}

const [mode, ...files] = process.argv.slice(2)
if (mode === 'make') generate(...files)
else if (mode === 'check') await compare(...files)
else throw Error('Use make SCENE.js NEW.js or check NODE.out NODE-DRAWS.out NATIVE-DRAWS.out')
