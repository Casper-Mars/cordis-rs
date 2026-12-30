// P1-04 黄金对照的公用件：pin 的三个源文件（取 / 校验 sha256 / 拷进 .p1-ts-snapshot 并追加一行导出）、
// 6 个纯函数的 TS 侧调用与结果归一化（消息剥掉 id）、sha256 与深比较。
// 只依赖 node 内建模块 + pin 住的 TS 源码（经 hook.mjs 映射到 shim/）；不联网、不装 npm。
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))

export const repoRoot = join(here, '..', '..', '..')
export const fixturesDir = join(repoRoot, 'crates', 'dsh-core', 'tests', 'fixtures', 'p1-04')
export const snapshotDir = join(here, '.p1-ts-snapshot')

export const PIN = 'e018ed8b99eca2bef24dcd5299146e4e9ab002c4'
export const SAMPLE_SCHEMA = 'p1-04-golden-v1'
export const MANIFEST_SCHEMA = 'p1-04-fixtures-v1'
export const VERDICT_SCHEMA = 'p1-04-ts-verdict-v1'
/** 上游没导出这两个名字：校验 pin 的 sha256 之后追加成导出（夹具 README 记了这行与理由）。 */
export const APPENDED_EXPORT = 'export { orderTools, validateToolOrder };'

/** pin 的三个源文件与它们的 sha256（改 pin 必须同步改这里与 manifest.json）。 */
export const SOURCES = [
  {
    file: 'index.ts',
    path: 'packages/core/system-prompt/src/index.ts',
    sha256: '9b408625d7405babe2ada729ad79ccd04404d019ddaf96e995c1bdcb51b484d6',
    appendedExport: APPENDED_EXPORT,
  },
  {
    file: 'admission.ts',
    path: 'packages/core/system-prompt/src/admission.ts',
    sha256: '800ceb3e10a085767edee6cdfbac75aa55aa9e43bcef8678e0a7109c59a66573',
    appendedExport: null,
  },
  {
    file: 'projection.ts',
    path: 'packages/core/system-prompt/src/projection.ts',
    sha256: '608cc48b3c616dc1ed89ce3c62013ecabef846807fdbc290835b37632dc93593',
    appendedExport: null,
  },
]

export function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex')
}

export function writeJson(path, value) {
  writeFileSync(path, JSON.stringify(value, null, 2) + '\n')
}

function snapshotStatus(marker) {
  if (!existsSync(marker)) return { ok: false, reason: 'marker 不存在' }
  let recorded
  try {
    recorded = JSON.parse(readFileSync(marker, 'utf8'))
  } catch {
    return { ok: false, reason: 'marker 读不出 JSON' }
  }
  if (recorded.pin !== PIN) return { ok: false, reason: 'marker 的 pin 不是 ' + PIN }
  for (const source of SOURCES) {
    const entry = (recorded.sources ?? []).find((candidate) => candidate.file === source.file)
    if (
      entry === undefined ||
      entry.path !== source.path ||
      entry.sha256 !== source.sha256 ||
      (entry.appendedExport ?? null) !== (source.appendedExport ?? null) ||
      typeof entry.snapshotSha256 !== 'string'
    ) {
      return { ok: false, reason: 'marker 缺 ' + source.file + ' 的条目 / 条目过期' }
    }
    const target = join(snapshotDir, source.file)
    if (!existsSync(target)) return { ok: false, reason: '快照文件不在：' + source.file }
    // 复用路径也重算字节：本地改过快照会被发现（不能只信 marker）。
    const actual = sha256(readFileSync(target))
    if (actual !== entry.snapshotSha256) {
      return {
        ok: false,
        reason: source.file + ' 的字节与 marker 记录的 snapshotSha256 不符（盘上 ' + actual + ' ≠ ' + entry.snapshotSha256 + '）',
      }
    }
  }
  return { ok: true, reason: '' }
}

/**
 * 确保 .p1-ts-snapshot/ 就位（快照就位且字节与 marker 记录一致才跳过：离线复跑不摸上游）。
 * 未就位（或字节被改过）时按 pin 从 P1_TS_UPSTREAM 指的本地 checkout 用 git show 取三个源文件，
 * **先校验 pin 的 sha256 再追加导出**，marker 记原始 sha256 与**追加导出之后的 snapshotSha256**（复用路径重算后者）。
 */
export function ensureSnapshot() {
  const marker = join(snapshotDir, '.sources.json')
  const status = snapshotStatus(marker)
  if (status.ok) return { reused: true }
  const upstream = process.env.P1_TS_UPSTREAM
  if (!upstream) {
    throw new Error(
      '快照 .p1-ts-snapshot/ 不可用（' + status.reason + '）且 P1_TS_UPSTREAM 未设：给本地上游 checkout（含 pin ' + PIN + '）的路径，按 git show <pin>:<path> 取 3 个源文件',
    )
  }
  mkdirSync(snapshotDir, { recursive: true })
  const entries = []
  for (const source of SOURCES) {
    const bytes = execFileSync('git', ['-C', upstream, 'show', PIN + ':' + source.path], {
      maxBuffer: 64 * 1024 * 1024,
    })
    const sha = sha256(bytes)
    if (sha !== source.sha256) {
      throw new Error(
        'pin 源文件 ' + source.path + ' 的 sha256 与预期不符：' + sha + ' != ' + source.sha256 + '（pin 或上游变了？）',
      )
    }
    let content = bytes.toString('utf8')
    if (source.appendedExport !== null) content += '\n' + source.appendedExport + '\n'
    const snapshotBytes = Buffer.from(content, 'utf8')
    writeFileSync(join(snapshotDir, source.file), snapshotBytes)
    entries.push({
      file: source.file,
      path: source.path,
      sha256: source.sha256,
      appendedExport: source.appendedExport,
      snapshotSha256: sha256(snapshotBytes),
    })
  }
  writeJson(marker, { pin: PIN, sources: entries })
  return { reused: false }
}

let cached = null

/** 载入 pin 的 TS 模块（index.ts 的导出 + admission.ts 的两个纯函数）。 */
export async function loadTs() {
  if (cached !== null) return cached
  const index = await import(pathToFileURL(join(snapshotDir, 'index.ts')).href)
  const admission = await import(pathToFileURL(join(snapshotDir, 'admission.ts')).href)
  cached = {
    renderPrompt: index.renderPrompt,
    renderContextSections: index.renderContextSections,
    joinContextSections: index.joinContextSections,
    orderTools: index.orderTools,
    validateToolOrder: index.validateToolOrder,
    assembleSystemAdmission: admission.assembleSystemAdmission,
    assertDistinctSections: admission.assertDistinctSections,
  }
  return cached
}

/** 夹具里的中性装配面 → TS 的 PromptAssembly（variables 是 record，null 值还原成 undefined）。 */
function toAssembly(input) {
  const variables = {}
  for (const entry of input.variables ?? []) {
    variables[entry.name] = entry.value === null ? undefined : entry.value
  }
  return {
    sections: input.sections ?? [],
    contexts: input.contexts ?? [],
    variables,
  }
}

/** 消息的另一半不参与比对：TS 是 randomUUID、Rust 是派生（两边都先剥 id）。 */
function withoutId(message) {
  const { id: _id, ...rest } = message
  return rest
}

function toolSchemaOut(schema) {
  const out = { name: schema.name, description: schema.description, parameters: schema.parameters }
  if (schema.deferLoading !== undefined) out.deferLoading = schema.deferLoading
  return out
}

/** 黄金对照的已知函数名（generate / verify / runTs 都先对它校验：拼错不能安静变成一份 error 样本）。 */
export const GOLDEN_FUNCTIONS = new Set([
  'renderPrompt',
  'renderContextSections',
  'joinContextSections',
  'assembleSystemAdmission',
  'assertDistinctSections',
  'orderTools',
  'validateToolOrder',
])

/**
 * 在 TS 侧跑一个纯函数：成功 ⇒ {ok: 结果}，抛错 ⇒ {error: {message}}（整条消息与 Rust 的 Display 对齐）。
 * 输入是夹具里的中性 JSON 形态（见 generate.mjs 的用例表与 fixtures/p1-04/README.md）。
 */
export async function runTs(fn, input) {
  if (!GOLDEN_FUNCTIONS.has(fn)) throw new Error('unknown golden function: ' + fn)
  const ts = await loadTs()
  try {
    switch (fn) {
      case 'renderPrompt':
        return { ok: ts.renderPrompt(toAssembly(input)) }
      case 'renderContextSections':
        return {
          ok: ts
            .renderContextSections(toAssembly(input))
            .map((section) => ({ name: section.name, text: section.text })),
        }
      case 'joinContextSections':
        return { ok: ts.joinContextSections(input.sections ?? []) }
      case 'assembleSystemAdmission': {
        const result = ts.assembleSystemAdmission(input.state, input.sections ?? [])
        if (result.kind === 'append') {
          return { ok: { kind: 'append', messages: result.messages.map(withoutId) } }
        }
        return { ok: { kind: 'rebuild', message: withoutId(result.message) } }
      }
      case 'assertDistinctSections':
        ts.assertDistinctSections(input.sections ?? [])
        return { ok: null }
      case 'orderTools': {
        const order = input.order === null || input.order === undefined ? undefined : input.order
        const known = new Set(input.knownNames ?? [])
        const result = ts.orderTools(structuredClone(input.schemas ?? []), order, known)
        return { ok: result.map(toolSchemaOut) }
      }
      case 'validateToolOrder': {
        const order = input.order === null || input.order === undefined ? null : input.order
        const result = ts.validateToolOrder(order)
        return { ok: result === undefined ? null : [...result] }
      }
      default:
        throw new Error('unknown golden function: ' + fn)
    }
  } catch (error) {
    return { error: { message: error instanceof Error ? error.message : String(error) } }
  }
}

/** 深比较（对象只看键值不看键序；数组有序）。 */
export function deepEqual(a, b) {
  if (a === b) return true
  if (typeof a !== typeof b || a === null || b === null || typeof a !== 'object') return false
  if (Array.isArray(a) !== Array.isArray(b)) return false
  if (Array.isArray(a)) {
    return a.length === b.length && a.every((item, index) => deepEqual(item, b[index]))
  }
  const aKeys = Object.keys(a).filter((key) => a[key] !== undefined)
  const bKeys = Object.keys(b).filter((key) => b[key] !== undefined)
  if (aKeys.length !== bKeys.length) return false
  return aKeys.every((key) => deepEqual(a[key], b[key]))
}
