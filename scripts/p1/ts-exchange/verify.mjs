#!/usr/bin/env node
// P1-02 三向交换：TS 判官（离线）。读 fixtures/p1-02/manifest.json 列出的每一份样本，逐份：
//   1. 文件在、sha256 与 manifest 一致、字节数与 manifest 一致；
//   2. 按后缀的编码解出 header + events（不压缩档逐行；zstd 档先做帧结构扫描再解帧明文），
//      事件条数 / 最大 seq / header id 与 manifest 一致；
//   3. 每条落盘行过 V4 行准入，事件表过 V4 关系账本（TS 判「拒」的 Rust 也得拒）；
//   4. --write-verdict 时把逐份结果写成 ts-verdict.json（sha 与 manifest 同源，改样本必须重跑）。
//
//   node --experimental-transform-types --import ./hook.mjs ./verify.mjs [--write-verdict]
//
// 样本目录（manifest 的 path 相对 fixtures 根）；不联网、不改样本。
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { zstdDecompressSync } from 'node:zlib'
import {
  assertRelationships,
  assertRowAdmission,
  decodeArtifact,
  scanZstdFrames,
  sha256,
  splitRows,
} from './lib.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const repo = join(here, '..', '..', '..')
const fixtures = join(repo, 'crates', 'dsh-core', 'tests', 'fixtures', 'p1-02')
const writeVerdict = process.argv.includes('--write-verdict')
const PIN = 'e018ed8b99eca2bef24dcd5299146e4e9ab002c4'

const manifest = JSON.parse(readFileSync(join(fixtures, 'manifest.json'), 'utf8'))
let failed = 0
const results = {}

function fail(name, detail) {
  failed += 1
  console.error('FAIL ' + name + ': ' + detail)
}

for (const sample of manifest.samples) {
  const name = sample.name
  const path = join(fixtures, sample.path)
  if (!existsSync(path)) {
    fail(name, 'sample file is missing: ' + sample.path)
    continue
  }
  const bytes = readFileSync(path)
  const sha = sha256(bytes)
  const facts = {
    path: sample.path,
    encoding: sample.encoding,
    sha256: sha,
    bytes: bytes.length,
    decoded: false,
    relationships: false,
    events: 0,
    headerId: null,
  }
  let ok = true
  const failHere = (detail) => { ok = false; fail(name, detail) }
  try {
    if (sha !== sample.sha256) failHere('sha256 ' + sha + ' != manifest ' + sample.sha256)
    if (bytes.length !== sample.bytes) failHere('bytes ' + bytes.length + ' != manifest ' + sample.bytes)
    // 后缀与 manifest 的 encoding 必须对得上（后缀决定读法；写错后缀就是读法错）。
    const isZstd = sample.path.endsWith('.jsonl.zstd')
    if (isZstd !== (sample.encoding === 'zstd')) failHere('suffix and encoding disagree (' + sample.path + ' vs ' + sample.encoding + ')')
    let text
    if (isZstd) {
      const scan = scanZstdFrames(bytes)
      if (scan.tornStart !== null) failHere('torn zstd frame at byte ' + scan.tornStart)
      if (scan.frames.length === 0) failHere('no zstd frames')
      if (scan.frames.some((frame) => !frame.checksum)) failHere('a zstd frame lacks the content checksum flag')
      facts.frames = scan.frames.length
      text = zstdDecompressSync(bytes).toString('utf8')
      // 首帧必须正好是一行 header（与 Rust 的 assert_header_frame 同口径）。
      const first = scan.frames[0]
      const firstFrame = first === undefined ? '' : zstdDecompressSync(bytes.subarray(first.start, first.end)).toString('utf8')
      if (!firstFrame.endsWith('\n') || firstFrame.slice(0, -1).includes('\n')) {
        failHere('first frame is not exactly one header line')
      }
    } else {
      text = bytes.toString('utf8')
    }
    splitRows(text)
    const artifact = decodeArtifact(text)
    facts.decoded = true
    facts.headerId = artifact.header.id
    facts.events = artifact.events.length
    if (artifact.events.length !== sample.events) {
      failHere('events ' + artifact.events.length + ' != manifest ' + sample.events)
    }
    for (const [index, event] of artifact.events.entries()) {
      if (event.seq !== index) failHere('event ' + index + ' carries seq ' + event.seq)
    }
    assertRowAdmission(artifact.rows)
    assertRelationships(artifact.header, artifact.events, artifact.inheritedEventCount)
    facts.relationships = true
  } catch (error) {
    failHere(error instanceof Error ? error.message : String(error))
  }
  results[name] = facts
  console.log((ok ? 'ok   ' : 'FAIL ') + name + ': sha256=' + sha + ' bytes=' + bytes.length + ' events=' + facts.events + ' decoded=' + facts.decoded + ' relationships=' + facts.relationships)
}

// verdict 必须覆盖 manifest 的每一份样本（少一份就是「某样本没有 verdict」）。
for (const sample of manifest.samples) {
  if (results[sample.name] === undefined) fail(sample.name, 'no verdict entry')
}
for (const name of Object.keys(results)) {
  if (!manifest.samples.some((sample) => sample.name === name)) fail(name, 'verdict entry without a manifest sample')
}

if (failed > 0) {
  console.error('ts-verdict 失败：' + failed + ' 项')
  process.exit(1)
}

const verdict = {
  schema: 'p1-02-ts-verdict-v1',
  producedBy: 'scripts/p1/ts-exchange/verify.mjs',
  upstream: { baseline: PIN, codec: '@deepseek-ai/dsh-session-format-v3-to-v4#releasedV4SessionFormatCodec' },
  node: process.version,
  mode: 'offline',
  result: 'pass',
  samples: results,
}
if (writeVerdict) {
  writeFileSync(join(fixtures, 'ts-verdict.json'), JSON.stringify(verdict, null, 2) + '\n')
  console.log('wrote ts-verdict.json')
}
console.log('ts-verdict 通过：' + manifest.samples.length + ' 份样本（解码 / 行准入 / 关系账本 / sha 全过）')
