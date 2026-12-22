// Untimed diagnostic. Keep only a length and SHA-256 per update, so a
// complete run can verify gigabytes of transient state without retaining
// the entire stream or adding a hashing implementation to the guest.
import { strict as assert } from 'node:assert'
import { spawn, execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { once } from 'node:events'
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmdirSync, unlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'

function generate(source, destination, policy = 'all') {
  assert.ok(['all', 'checkpoints'].includes(policy))
  assert.ok(source && destination && resolve(source) !== resolve(destination))
  const temp = mkdtempSync(join(tmpdir(), 'lumen-replay-'))
  try {
    let path = join(temp, 'checkpoints.js')
    execFileSync(process.execPath, [join(import.meta.dirname, 'checkpoints.mjs'), 'make', source, path])
    const scene = readFileSync(source, 'utf8').includes('metrics.firstDraw')
    if (scene) {
      const both = join(temp, 'with-commands.js')
      execFileSync(process.execPath, [join(import.meta.dirname, 'draws.mjs'), 'make', path, both])
      path = both
    }
    const code = readFileSync(path, 'utf8')
    const at = code.lastIndexOf('// <stdin>')
    assert.ok(at > 0)
    let entry = code.slice(at)
    const replace = (before, after) => {
      assert.equal(entry.split(before).length, 2, 'Expected one ' + before)
      entry = entry.replace(before, () => after)
    }
    if (policy === 'all') {
      replace('game2.update(0.075);',
        '{ game2.update(0.075); console.log("!" + JSON.stringify(game2.state)); }')
      if (scene) {
        const frame = 'village2.update(1 / 60);'
        replace(frame, frame + '\n      console.log("!" + JSON.stringify(village2.state));')
      }
    }
    writeFileSync(destination, code.slice(0, at) + entry, { flag: 'wx' })
  } finally {
    for (const name of ['checkpoints.js', 'with-commands.js']) {
      const file = join(temp, name)
      if (existsSync(file)) unlinkSync(file)
    }
    rmdirSync(temp)
  }
}

const digest = text => createHash('sha256').update(text).digest('hex')

async function collect(program, directory, scope, expected, reference) {
  assert.ok(program && directory && ['village', 'scene'].includes(scope))
  assert.ok(/^\d+$/.test(expected))
  const native = !program.endsWith('.js')
  assert.ok(!native || /\.exe$/i.test(program), 'Use a benchmark JS or a hosted console executable')
  const baseline = reference && JSON.parse(readFileSync(join(reference, 'updates.json'), 'utf8'))
  if (baseline) assert.equal(baseline.scope, scope)
  mkdirSync(directory, { recursive: true })
  const file = name => join(directory, name)
  assert.ok(!existsSync(file('updates.json')), 'Use a fresh output directory')
  const checkpoints = openSync(file('checkpoints.out'), 'wx')
  const scene = scope === 'scene'
  const draws = scene && openSync(file('draws.out'), 'wx')
  const child = spawn(native ? resolve(program) : process.execPath, native ? [] : [resolve(program)],
    { windowsHide: true, stdio: ['ignore', 'pipe', 'inherit'] })
  const exit = once(child, 'close')
  const events = createInterface({input: child.stdout, crlfDelay: Infinity})
  const tail = [], updates = [], changed = []
  const all = createHash('sha256')
  let bytes = 0
  try {
    for await (const line of events) {
      if (line.startsWith('!')) {
        const text = line.slice(1)
        const n = updates.length
        const size = Buffer.byteLength(text)
        assert.ok(size > 1 && text.startsWith('{') && text.endsWith('}'))
        const sha256 = digest(text)
        updates.push({bytes: size, sha256})
        all.update(text).update('\n')
        bytes += size
        if (baseline && (size !== baseline.updates[n]?.bytes || sha256 !== baseline.updates[n]?.sha256)) {
          if (!changed.length) writeFileSync(file('first-difference.json'), text)
          changed.push(n + 1)
        }
      } else if (line.startsWith('@')) {
        assert.ok(scene)
        writeFileSync(draws, line + '\n')
      } else if (line.length) {
        writeFileSync(checkpoints, line + '\n')
        tail.push(line)
        if (tail.length > 2) tail.shift()
      }
    }
    const [status, signal] = await exit
    assert.deepEqual([status, signal], [0, null], 'Replay process failed')
    assert.equal(tail.length, 2)
    if (scene) writeFileSync(draws, tail.join('\n') + '\n')
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill()
    closeSync(checkpoints)
    if (scene) closeSync(draws)
  }
  const summary = {scope, count: updates.length, bytes, sha256: all.digest('hex'), changed}
  writeFileSync(file('updates.json'), JSON.stringify({...summary, updates}, null, 2) + '\n')
  console.log(JSON.stringify(summary))
  assert.equal(updates.length, Number(expected))
  if (baseline) {
    assert.equal(changed.length, 0, 'First differing update ' + changed[0])
    assert.equal(summary.count, baseline.count)
    assert.equal(summary.bytes, baseline.bytes)
    assert.equal(summary.sha256, baseline.sha256)
  }
}

const [action, ...args] = process.argv.slice(2)
if (action === 'make') generate(...args)
else if (action === 'run') await collect(...args)
else throw Error('Use make INPUT.js NEW.js [all|checkpoints] or run PROGRAM OUTPUT_DIR scene|village UPDATES [NODE_DIR]')
