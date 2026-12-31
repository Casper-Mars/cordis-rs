#!/usr/bin/env node
// P1-04 黄金对照：TS 判官（离线）。读 fixtures/p1-04/manifest.json 列出的每一份样本，逐份：
//   1. 文件在、sha256 与字节数与清单一致；
//   2. 按样本的 function / input 在 TS 侧重跑一次，结果必须逐字段等于 expect（期望就是 TS 上次跑出来的）；
//   3. --write-verdict 时把逐份结果写成 ts-verdict.json（sha 与 manifest 同源，改样本必须重跑）。
//
//   node --import ./hook.mjs ./verify.mjs [--write-verdict]
//
// 不联网、不改样本。ts-verdict.json 里的结论必须来自一次真跑：跑不起来就别写这个文件（退化条件）。
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import {
  GOLDEN_FUNCTIONS,
  MANIFEST_SCHEMA,
  PIN,
  SAMPLE_SCHEMA,
  SOURCES,
  VERDICT_SCHEMA,
  deepEqual,
  ensureSnapshot,
  fixturesDir,
  runTs,
  sha256,
  writeJson,
} from './lib.mjs'

const writeVerdict = process.argv.includes('--write-verdict')

const manifest = JSON.parse(readFileSync(join(fixturesDir, 'manifest.json'), 'utf8'))
if (manifest.schema !== MANIFEST_SCHEMA) {
  console.error('FAIL manifest.json 的 schema 不对：' + manifest.schema)
  process.exit(1)
}
if (manifest.upstream?.baseline !== PIN) {
  console.error('FAIL manifest.json 的 upstream.baseline 不是 pin ' + PIN)
  process.exit(1)
}
const sourcesOk = SOURCES.every((source) =>
  (manifest.upstream.sources ?? []).some(
    (entry) => entry.path === source.path && entry.sha256 === source.sha256,
  ),
)
if (!sourcesOk) {
  console.error('FAIL manifest.json 的 upstream.sources 与本 harness 的 pin 源文件 sha256 不一致')
  process.exit(1)
}

ensureSnapshot()
console.log('snapshot 就位（pin ' + PIN + '）：.p1-ts-snapshot/')

let failed = 0
const results = {}
const fail = (name, detail) => {
  failed += 1
  console.error('FAIL ' + name + ': ' + detail)
}

for (const entry of manifest.samples) {
  const name = entry.name
  const path = join(fixturesDir, entry.path)
  if (!existsSync(path)) {
    fail(name, 'sample file is missing: ' + entry.path)
    continue
  }
  const bytes = readFileSync(path)
  const sha = sha256(bytes)
  let ok = true
  const failHere = (detail) => {
    ok = false
    fail(name, detail)
  }
  if (sha !== entry.sha256) failHere('sha256 ' + sha + ' != manifest ' + entry.sha256)
  if (bytes.length !== entry.bytes) failHere('bytes ' + bytes.length + ' != manifest ' + entry.bytes)
  if (entry.encoding !== 'utf8' || !entry.path.endsWith('.json')) {
    failHere('suffix and encoding disagree (' + entry.path + ' vs ' + entry.encoding + ')')
  }
  const sample = JSON.parse(bytes.toString('utf8'))
  if (sample.schema !== SAMPLE_SCHEMA) failHere('sample schema ' + sample.schema + ' != ' + SAMPLE_SCHEMA)
  if (sample.name !== name) failHere('sample name ' + sample.name + ' != manifest ' + name)
  if (sample.function !== entry.function) {
    failHere('sample function ' + sample.function + ' != manifest ' + entry.function)
  }
  if (!GOLDEN_FUNCTIONS.has(sample.function)) {
    failHere('unknown golden function ' + sample.function)
  }
  const expectOk = sample.expect?.ok !== undefined && sample.expect?.error === undefined
  const expectError = sample.expect?.error !== undefined && sample.expect?.ok === undefined
  if (!expectOk && !expectError) failHere('sample expect must carry exactly one of ok / error')
  const actual = await runTs(sample.function, sample.input)
  if (!deepEqual(actual, sample.expect)) {
    failHere('TS rerun differs from the stored expect: ' + JSON.stringify(actual))
  }
  results[name] = {
    path: entry.path,
    function: entry.function,
    encoding: entry.encoding,
    sha256: sha,
    bytes: bytes.length,
    result: ok ? 'pass' : 'fail',
  }
  console.log(
    (ok ? 'ok   ' : 'FAIL ') +
      name +
      ': sha256=' +
      sha +
      ' bytes=' +
      bytes.length +
      ' ' +
      (expectError ? 'error-message' : 'value') +
      ' result=' +
      results[name].result,
  )
}

const wanted = new Set(manifest.samples.map((sample) => sample.name))
for (const name of wanted) {
  if (results[name] === undefined) fail(name, 'no verdict entry')
}
for (const name of Object.keys(results)) {
  if (!wanted.has(name)) fail(name, 'verdict entry without a manifest sample')
}
if (manifest.samples.length === 0) fail('manifest', 'samples is empty')

if (failed > 0) {
  console.error('ts-verdict 失败：' + failed + ' 项')
  process.exit(1)
}

const verdict = {
  schema: VERDICT_SCHEMA,
  producedBy: 'scripts/p1/prompt-golden/verify.mjs',
  upstream: {
    baseline: PIN,
    sources: SOURCES.map((source) => ({ path: source.path, sha256: source.sha256 })),
  },
  node: process.version,
  mode: 'offline',
  result: 'pass',
  samples: results,
}
if (writeVerdict) {
  writeJson(join(fixturesDir, 'ts-verdict.json'), verdict)
  console.log('wrote ts-verdict.json')
}
console.log(
  'ts-verdict 通过：' +
    manifest.samples.length +
    ' 份样本（TS 重跑 = expect / sha / 字节数 / 函数名全过；node ' +
    process.version +
    '）',
)
