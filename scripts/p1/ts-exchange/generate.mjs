#!/usr/bin/env node
// P1-02 三向交换：生成 3 份 v4 样本（S1 上游夹具原件 / S2 zstd / S3 审批）到 fixtures 目录。
//
//   node --experimental-transform-types --import ./hook.mjs ./generate.mjs
//
// 前置：bash fetch-pin.sh 已把 pin 住的 codec 与上游夹具取到 .p1-ts-snapshot/（离线复跑不需要网络）。
// 生成结果只是这批样本的**原始字节**；sha / 字节数写进 manifest.json（由人核）并印在这里。
// 两档的「TS 写」都在这里：S1 是上游夹具原件（不经 codec 重写）；S2 = S1 经 codec 往返后再按
// 「header 首帧 + 每条事件一个帧」压成 zstd（node:zlib，每帧带内容校验和）；S3 是全合成的审批样本，
// 由 codec 的 encodeHeader / encodeEvent 编出来。
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { zstdDecompressSync } from 'node:zlib'
import {
  assertRelationships,
  assertRowAdmission,
  decodeArtifact,
  encodeArtifact,
  sha256,
  zstdFrame,
} from './lib.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const repo = join(here, '..', '..', '..')
const fixtures = join(repo, 'crates', 'dsh-core', 'tests', 'fixtures', 'p1-02')
const snapshot = join(here, '.p1-ts-snapshot')
const upstreamPlainPath = join(
  snapshot,
  'packages/experimental/webworker-runtime/tests/fixtures/vfs-example/home/sessions/--dsh-workspace--/preview-showcase/session.v4.jsonl',
)

function write(rel, bytes) {
  const path = join(fixtures, rel)
  mkdirSync(dirname(path), { recursive: true })
  writeFileSync(path, bytes)
  console.log(`wrote ${rel} bytes=${bytes.length} sha256=${sha256(bytes)}`)
}

if (!existsSync(upstreamPlainPath)) {
  console.error('FAIL 上游夹具不在 .p1-ts-snapshot 里：先跑 bash scripts/p1/ts-exchange/fetch-pin.sh')
  process.exit(1)
}

// ---- S1：上游 pin 的真实 v4 文件（原件入仓，不重写） ----
const s1Bytes = readFileSync(upstreamPlainPath)
const s1Text = s1Bytes.toString('utf8')
const s1 = decodeArtifact(s1Text)
// 自证：这份夹具就是当前 codec 的规范字节（重编一次必须逐字节相等，否则「S2 由 codec 编」没有意义）。
const roundtrip = encodeArtifact(s1.header, s1.events)
if (roundtrip !== s1Text) {
  console.error('FAIL codec roundtrip of the upstream plain fixture is not byte-identical')
  process.exit(1)
}
assertRowAdmission(s1.rows)
assertRelationships(s1.header, s1.events, s1.inheritedEventCount)
write('ts-v4-plain/session.v4.jsonl', s1Bytes)
console.log(`S1: header=${s1.header.id} events=${s1.events.length} inherited=${s1.inheritedEventCount}`)

// ---- S2：zstd 档（codec 编的同一批行 → header 首帧 + 每条事件一个帧） ----
const frames = [zstdFrame(s1.rows[0] + '\n')]
for (const row of s1.rows.slice(1)) frames.push(zstdFrame(row + '\n'))
const s2Bytes = Buffer.concat(frames)
// 自证：帧串解回来的明文就是 S1 的行字节（编码没改语义）。
const decompressed = zstdDecompressSync(s2Bytes).toString('utf8')
if (decompressed !== s1Text) {
  console.error('FAIL zstd roundtrip does not reproduce the plain rows')
  process.exit(1)
}
write('ts-v4-zstd/session.v4.jsonl.zstd', s2Bytes)
console.log(`S2: frames=${frames.length} (1 header + ${frames.length - 1} events)`)

// ---- S3：审批样本（全合成；codec 编码） ----
const T = 1787472000000
const approvalHeader = {
  version: 4,
  id: 'ts-approval',
  createdAt: T,
  cwd: '/dsh/workspace',
  isSeeded: false,
  delegationDepth: 0,
}
const approvalEvents = [
  { type: 'turn/start', seq: 0, time: T, data: { turn: 1 } },
  {
    type: 'request/header',
    seq: 1,
    time: T + 1,
    data: { header: { config: { provider: 'p', model: 'm' } }, reason: 'initial' },
  },
  { type: 'step/start', seq: 2, time: T + 2, data: { turn: 1, step: 1 } },
  {
    type: 'user/message',
    seq: 3,
    time: T + 3,
    surfaceOp: 'append',
    data: {
      id: 'm-1',
      role: 'user',
      content: [{ type: 'text', text: 'hello' }],
      source: { kind: 'user' },
    },
  },
  {
    type: 'assistant/message',
    seq: 4,
    time: T + 4,
    surfaceOp: 'append',
    data: {
      turn: 1,
      step: 1,
      message: {
        id: 'm-2',
        role: 'assistant',
        content: [{ type: 'tool-call', id: 'call-1', name: 'probe', arguments: '{}' }],
        source: { kind: 'model', provider: 'p', model: 'm' },
      },
      stream: [],
    },
  },
  {
    type: 'tool/call',
    seq: 5,
    time: T + 5,
    data: { turn: 1, step: 1, callId: 'call-1', name: 'probe', arguments: '{}' },
  },
  { type: 'approval/asked', seq: 6, time: T + 6, data: { callId: 'call-1', tool: 'probe' } },
  { type: 'approval/decided', seq: 7, time: T + 7, data: { callId: 'call-1', approved: true } },
  {
    type: 'tool/result',
    seq: 8,
    time: T + 8,
    surfaceOp: 'append',
    data: {
      turn: 1,
      step: 1,
      message: {
        id: 'm-3',
        role: 'tool',
        content: [{ type: 'text', text: 'ok' }],
        source: { kind: 'tool', callId: 'call-1' },
        toolCallId: 'call-1',
      },
    },
  },
  { type: 'step/end', seq: 9, time: T + 9, data: { turn: 1, step: 1 } },
  { type: 'turn/end', seq: 10, time: T + 10, data: { turn: 1, reason: { kind: 'completed' } } },
]
const s3Text = encodeArtifact(approvalHeader, approvalEvents)
// 自证：codec 能把自己编的行读回来（严格模式 + 行准入 + 关系账本）。
const s3 = decodeArtifact(s3Text)
if (s3.events.length !== approvalEvents.length) {
  console.error('FAIL the approval sample does not decode back to the same event count')
  process.exit(1)
}
assertRowAdmission(s3.rows)
assertRelationships(s3.header, s3.events, s3.inheritedEventCount)
write('ts-approval/session.v4.jsonl', Buffer.from(s3Text, 'utf8'))
console.log(`S3: header=${s3.header.id} events=${s3.events.length} types=${[...new Set(s3.events.map((event) => event.type))].join(',')}`)

console.log('generate ok（把上面每条 sha256 / bytes 抄进 manifest.json；R1 / R2 由 Rust 用例写出）')
