#!/usr/bin/env node
// P1-04 黄金对照：从 pin 的 TS 源（3 文件）产出 6 个纯函数的对拍样本到 fixtures/p1-04/ 并重写 manifest.json。
//
//   node --import ./hook.mjs ./generate.mjs
//
// 前置：快照 .p1-ts-snapshot/ 就位（首次由 P1_TS_UPSTREAM 指的本地 checkout 按 pin 取并校验 sha256）；
// 就位后离线复跑不碰上游。TS 是这批样本的判据：expect 全部由 TS 侧算出来（不手写）。
// 改样本必须重跑 scripts/p1/prompt-golden/run.sh（generate + verify），再跑 sha 门。
import { mkdirSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import {
  APPENDED_EXPORT,
  GOLDEN_FUNCTIONS,
  MANIFEST_SCHEMA,
  PIN,
  SAMPLE_SCHEMA,
  SOURCES,
  ensureSnapshot,
  fixturesDir,
  runTs,
  sha256,
  writeJson,
} from './lib.mjs'

const FAMILIES = ['render-prompt', 'context-snapshot', 'admission', 'tool-order']

const active = (name, order, text, extra = {}) => ({ kind: 'active', name, order, text, complete: false, ...extra })
const retired = (name, order, notice, extra = {}) => ({ kind: 'retired', name, order, notice, complete: false, ...extra })
const state = (sections, complete = false, needsRebuild = false) => ({ sections, complete, needsRebuild })
const tool = (name, description = 'tool ' + name) => ({ name, description, parameters: { type: 'object' } })
const section = (name, order, text, extra = {}) => ({ name, order, text, ...extra })

// 补充平面（U+1D518 = 𝔘）与私用区（U+E000）两个名字：UTF-16 码元序里 𝔘（0xD835…）< U+E000（0xE000），
// 而 UTF-8 / 标量值序会把 U+E000 排前面 —— 这一对钉住 D-P1-04-10 的口径。
const SUPPLEMENTARY_NAME = '\u{1D518}'
const PRIVATE_USE_NAME = '\uE000'
const BMP_NAME = '\uFF21'

/**
 * 用例表：一输入一期望（期望由 TS 侧算出，见 expectOf）。覆盖见 fixtures/p1-04/README.md 的覆盖表。
 * 输入是中性 JSON 形态：sections / contexts / variables（[{name, value}]，null = 未赋值）/ state 等。
 */
const CASES = [
  // ── renderPrompt ──────────────────────────────────────────────────────────
  {
    family: 'render-prompt',
    name: 'basic-trim-join',
    function: 'renderPrompt',
    description: '逐段 trim、纯空白段丢掉、段间恰两个换行；段内部空白原样保留',
    input: {
      sections: [
        section('alpha', 1, '  first line\n  second line  '),
        section('blank', 2, '  \n\t '),
        section('beta', 3, '\nbeta\r\n'),
      ],
      variables: [],
    },
  },
  {
    family: 'render-prompt',
    name: 'interpolate',
    function: 'renderPrompt',
    description: '严格插值：多个 {{name}} 被替换（值不二次扫描）',
    input: {
      sections: [
        section('model', 1, 'model={{model}} and provider={{provider}}'),
        section('again', 2, '{{model}}'),
      ],
      variables: [
        { name: 'model', value: 'deepseek-chat' },
        { name: 'provider', value: 'deepseek' },
      ],
    },
  },
  {
    family: 'render-prompt',
    name: 'interpolate-false',
    function: 'renderPrompt',
    description: 'interpolate:false 的段原样保留（只被 trim），同批的普通段照常插值',
    input: {
      sections: [
        section('literal', 1, '  {{model}} stays  ', { interpolate: false }),
        section('vars', 2, '{{model}}'),
      ],
      variables: [{ name: 'model', value: 'm' }],
    },
  },
  {
    family: 'render-prompt',
    name: 'retire-excluded',
    function: 'renderPrompt',
    description: 'retire 的段不出现',
    input: {
      sections: [section('gone', 1, 'old', { retire: true }), section('live', 2, 'new')],
      variables: [],
    },
  },
  {
    family: 'render-prompt',
    name: 'empty-all',
    function: 'renderPrompt',
    description: '全空（纯空白 / 空串 / 只有 retire 段）⇒ 空串',
    input: {
      sections: [
        section('a', 1, '  '),
        section('b', 2, ''),
        section('c', 3, 'x', { retire: true }),
      ],
      variables: [],
    },
  },
  {
    family: 'render-prompt',
    name: 'lone-open-braces',
    function: 'renderPrompt',
    description: '孤立 {{（后面没有 }}）是字面散文，不报错',
    input: { sections: [section('prose', 1, 'use {{ here')], variables: [{ name: 'model', value: 'm' }] },
  },
  {
    family: 'render-prompt',
    name: 'value-not-rescanned',
    function: 'renderPrompt',
    description: '替换值里的 {{sneaky}} 不再二次扫描（保持字面）',
    input: {
      sections: [section('sneaky', 1, '{{model}}')],
      variables: [{ name: 'model', value: '{{sneaky}}' }],
    },
  },
  {
    family: 'render-prompt',
    name: 'error-malformed-group',
    function: 'renderPrompt',
    description: '插值报错（一）：{{ 之后还有 }} 但不成组 ⇒ malformed prompt variable reference at "…"',
    input: { sections: [section('bad', 1, 'a {{b}c}} tail')], variables: [] },
  },
  {
    family: 'render-prompt',
    name: 'error-malformed-slice',
    function: 'renderPrompt',
    description: '插值报错（一）的 16 码元截断：at 是出错位置起最多 16 个 UTF-16 码元',
    input: {
      sections: [section('slice', 1, '{{a}bcdefghijklmnopqrstuvwxyz}} tail')],
      variables: [],
    },
  },
  {
    family: 'render-prompt',
    name: 'error-invalid-name-empty',
    function: 'renderPrompt',
    description: '插值报错（二）：{{}} 空名字 ⇒ malformed prompt variable reference "{{}}"',
    input: { sections: [section('empty-name', 1, 'x {{}} y')], variables: [{ name: 'model', value: 'm' }] },
  },
  {
    family: 'render-prompt',
    name: 'error-invalid-name-spaces',
    function: 'renderPrompt',
    description: '插值报错（二）：{{ model }} 带空白 ⇒ 不合 /^[a-z][a-z0-9_]*$/',
    input: { sections: [section('spaced', 1, 'x {{ model }} y')], variables: [{ name: 'model', value: 'm' }] },
  },
  {
    family: 'render-prompt',
    name: 'error-unknown-variable',
    function: 'renderPrompt',
    description: '插值报错（三）：未注册变量 ⇒ 附已注册清单（插入序）',
    input: {
      sections: [section('unknown', 1, '{{unknown}}')],
      variables: [
        { name: 'model', value: 'm' },
        { name: 'provider', value: 'p' },
      ],
    },
  },
  {
    family: 'render-prompt',
    name: 'error-unknown-prototype-name',
    function: 'renderPrompt',
    description: '插值报错（三）：{{constructor}} 按未注册处理（不看原型链）；注册清单为空 ⇒ (none)',
    input: { sections: [section('proto', 1, '{{constructor}}')], variables: [] },
  },
  {
    family: 'render-prompt',
    name: 'error-no-value',
    function: 'renderPrompt',
    description: '插值报错（四）：注册了但本次无值（null = TS undefined）',
    input: {
      sections: [section('novalue', 1, '{{model}}')],
      variables: [{ name: 'model', value: null }],
    },
  },

  // ── context-snapshot ─────────────────────────────────────────────────────
  {
    family: 'context-snapshot',
    name: 'render-sections-basic',
    function: 'renderContextSections',
    description: '归因（name + text）：空 text 过滤、不 trim、interpolate:false 原样、普通段插值',
    input: {
      contexts: [
        { name: 'cwd', order: 100, text: '  /work  ' },
        { name: 'empty', order: 105, text: '' },
        { name: 'literal', order: 110, text: '{{model}}', interpolate: false },
        { name: 'model', order: 115, text: 'model={{model}}' },
      ],
      variables: [{ name: 'model', value: 'deepseek' }],
    },
  },
  {
    family: 'context-snapshot',
    name: 'render-sections-all-empty',
    function: 'renderContextSections',
    description: '全部空 text ⇒ 空数组（没有活跃 context）',
    input: {
      contexts: [
        { name: 'a', order: 100, text: '' },
        { name: 'b', order: 105, text: '' },
      ],
      variables: [],
    },
  },
  {
    family: 'context-snapshot',
    name: 'render-sections-error',
    function: 'renderContextSections',
    description: 'context 插值报错的归属是 context（不是 section）',
    input: {
      contexts: [{ name: 'ctx', order: 1, text: '{{missing}}' }],
      variables: [{ name: 'model', value: 'm' }],
    },
  },
  {
    family: 'context-snapshot',
    name: 'join-basic',
    function: 'joinContextSections',
    description: '快照头逐字 + 两个换行 + body；段间两个换行',
    input: {
      sections: [
        { name: 'a', text: 'one' },
        { name: 'b', text: 'two' },
      ],
    },
  },
  {
    family: 'context-snapshot',
    name: 'join-single',
    function: 'joinContextSections',
    description: '单段快照',
    input: { sections: [{ name: 'only', text: 'only text' }] },
  },
  {
    family: 'context-snapshot',
    name: 'join-empty-list',
    function: 'joinContextSections',
    description: '空列表 ⇒ 空串（不是只有快照头）',
    input: { sections: [] },
  },
  {
    family: 'context-snapshot',
    name: 'join-one-empty-text',
    function: 'joinContextSections',
    description: '唯一一段 text 为空 ⇒ body 为空 ⇒ 空串',
    input: { sections: [{ name: 'a', text: '' }] },
  },

  // ── assembleSystemAdmission / assertDistinctSections ─────────────────────
  {
    family: 'admission',
    name: 'append-first',
    function: 'assembleSystemAdmission',
    description: '空状态 + 新段 ⇒ append 一条（无通知）',
    input: {
      state: state([]),
      sections: [active('alpha', 100, 'hello')],
    },
  },
  {
    family: 'admission',
    name: 'empty-head',
    function: 'assembleSystemAdmission',
    description: '空状态 + 无贡献 ⇒ append 空消息列表（空 head 预留是服务层的事，这里不写）',
    input: { state: state([]), sections: [] },
  },
  {
    family: 'admission',
    name: 'new-empty-text-not-written',
    function: 'assembleSystemAdmission',
    description: '新段文本为空 ⇒ 不写（空 updates）',
    input: { state: state([]), sections: [active('blank', 1, '')] },
  },
  {
    family: 'admission',
    name: 'delta-text-change',
    function: 'assembleSystemAdmission',
    description: '文本变 ⇒ 默认 replacement 通知在前、文本在后（noticeIndex [0]、contentIndex 1）',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }]),
      sections: [active('alpha', 100, 'hello world')],
    },
  },
  {
    family: 'admission',
    name: 'delta-custom-replacement',
    function: 'assembleSystemAdmission',
    description: '给了 replacement ⇒ 用它（两端 trim），仍是通知在前',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }]),
      sections: [active('alpha', 100, 'hello world', { replacement: '  Custom notice.  ' })],
    },
  },
  {
    family: 'admission',
    name: 'delta-blank-replacement',
    function: 'assembleSystemAdmission',
    description: 'replacement 为空串 ⇒ 不带通知（noticeIndex 省略、文本下标 0）',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }]),
      sections: [active('alpha', 100, 'hello world', { replacement: '' })],
    },
  },
  {
    family: 'admission',
    name: 'delta-text-emptied',
    function: 'assembleSystemAdmission',
    description: '已提交段的文本变空 ⇒ 默认 retirement 文案作通知，文本块为空串',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }]),
      sections: [active('alpha', 100, '')],
    },
  },
  {
    family: 'admission',
    name: 'delta-order-only',
    function: 'assembleSystemAdmission',
    description: '只改 order ⇒ 写且不带通知',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }]),
      sections: [active('alpha', 200, 'hello')],
    },
  },
  {
    family: 'admission',
    name: 'delta-mixed',
    function: 'assembleSystemAdmission',
    description: '文本变 + 新段 + 退役混合：写序按输入段序，下标连续',
    input: {
      state: state([
        { name: 'alpha', order: 100, text: 'a1' },
        { name: 'beta', order: 200, text: 'b1' },
      ]),
      sections: [
        active('alpha', 100, 'a2'),
        active('gamma', 300, 'g1'),
        retired('beta', 200, 'The earlier instructions from beta no longer apply.'),
      ],
    },
  },
  {
    family: 'admission',
    name: 'retire-committed',
    function: 'assembleSystemAdmission',
    description: '已提交段的退役记录 ⇒ retired 记录带 noticeIndex、没有 contentIndex',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }]),
      sections: [retired('alpha', 100, 'The earlier instructions from alpha no longer apply.')],
    },
  },
  {
    family: 'admission',
    name: 'retire-uncommitted-ignored',
    function: 'assembleSystemAdmission',
    description: '没提交过的退役不写（eligible 过滤掉）⇒ 空 updates',
    input: {
      state: state([]),
      sections: [retired('alpha', 100, 'The earlier instructions from alpha no longer apply.')],
    },
  },
  {
    family: 'admission',
    name: 'complete-enter',
    function: 'assembleSystemAdmission',
    description: 'complete 进入（false → true）⇒ 整份替换：complete supersession + 段、reset:true + complete:true',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }]),
      sections: [active('alpha', 100, 'hello', { complete: true })],
    },
  },
  {
    family: 'admission',
    name: 'complete-enter-no-instructions',
    function: 'assembleSystemAdmission',
    description: 'complete 进入但没有非空指令 ⇒ supersession 取「none of the earlier … apply」那一句',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }]),
      sections: [active('alpha', 100, '', { complete: true })],
    },
  },
  {
    family: 'admission',
    name: 'complete-exit',
    function: 'assembleSystemAdmission',
    description: 'complete 退出（true → false）⇒ 整份替换：sections supersession、reset:true 且不写 complete',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }], true),
      sections: [active('alpha', 100, 'hello')],
    },
  },
  {
    family: 'admission',
    name: 'rebuild',
    function: 'assembleSystemAdmission',
    description: 'needsRebuild ⇒ 只写有效指令：已提交的空文本段照写、新空文本段不写、无通知',
    input: {
      state: state(
        [
          { name: 'alpha', order: 100, text: 'hello' },
          { name: 'empty', order: 200, text: '' },
        ],
        false,
        true,
      ),
      sections: [
        active('alpha', 100, 'hello'),
        active('empty', 200, ''),
        active('fresh', 300, ''),
      ],
    },
  },
  {
    family: 'admission',
    name: 'rebuild-complete',
    function: 'assembleSystemAdmission',
    description: 'needsRebuild + complete ⇒ 每个 active 段都写（空文本也写），reset:true + complete:true',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }], false, true),
      sections: [active('alpha', 100, '', { complete: true }), active('fresh', 200, '')],
    },
  },
  {
    family: 'admission',
    name: 'unchanged',
    function: 'assembleSystemAdmission',
    description: '文本与 order 都没变 ⇒ 空 updates（append 空消息列表）',
    input: {
      state: state([{ name: 'alpha', order: 100, text: 'hello' }]),
      sections: [active('alpha', 100, 'hello')],
    },
  },
  {
    family: 'admission',
    name: 'distinct-ok',
    function: 'assertDistinctSections',
    description: 'assertDistinctSections：名字非空且唯一 ⇒ 通过',
    input: {
      sections: [active('alpha', 1, 'x'), retired('beta', 2, 'notice')],
    },
  },
  {
    family: 'admission',
    name: 'distinct-empty-name',
    function: 'assertDistinctSections',
    description: 'assertDistinctSections：空段名 ⇒ 报错',
    input: { sections: [active('', 1, 'x')] },
  },
  {
    family: 'admission',
    name: 'distinct-duplicate',
    function: 'assertDistinctSections',
    description: 'assertDistinctSections：同名两段 ⇒ 报错',
    input: { sections: [active('dup', 1, 'x'), retired('dup', 2, 'notice')] },
  },

  // ── orderTools / validateToolOrder ───────────────────────────────────────
  {
    family: 'tool-order',
    name: 'lexicographic-utf16',
    function: 'orderTools',
    description:
      '无配置 ⇒ 按名字字典序；补充平面 𝔘（U+1D518）排在 U+E000 与 U+FF21 之前（UTF-16 码元序，不是 UTF-8 / 标量值序）',
    input: {
      schemas: [
        tool(PRIVATE_USE_NAME),
        tool(SUPPLEMENTARY_NAME),
        tool('zeta'),
        tool(BMP_NAME),
        tool('alpha'),
      ],
      order: null,
      knownNames: ['alpha', 'zeta', SUPPLEMENTARY_NAME, PRIVATE_USE_NAME, BMP_NAME],
    },
  },
  {
    family: 'tool-order',
    name: 'configured-order',
    function: 'orderTools',
    description: '配置序：列名先展开，rest 处插入未列名的（按名字排序）',
    input: {
      schemas: [tool('read'), tool('write'), tool('glob'), tool('bash')],
      order: ['write', '<unlisted-tools>', 'read'],
      knownNames: ['read', 'write', 'glob', 'bash'],
    },
  },
  {
    family: 'tool-order',
    name: 'rest-first',
    function: 'orderTools',
    description: 'rest 在最前 ⇒ 未列名的按名字排序打头，列名随后',
    input: {
      schemas: [tool('write'), tool('read'), tool('glob')],
      order: ['<unlisted-tools>', 'write', 'read'],
      knownNames: ['read', 'write', 'glob'],
    },
  },
  {
    family: 'tool-order',
    name: 'rest-with-utf16-names',
    function: 'orderTools',
    description: 'rest 里的未列名工具按 UTF-16 名序插：𝔘 < U+E000 < alpha',
    input: {
      schemas: [tool('alpha'), tool(PRIVATE_USE_NAME), tool(SUPPLEMENTARY_NAME), tool('write')],
      order: ['write', '<unlisted-tools>'],
      knownNames: ['alpha', PRIVATE_USE_NAME, SUPPLEMENTARY_NAME, 'write'],
    },
  },
  {
    family: 'tool-order',
    name: 'unknown-single',
    function: 'orderTools',
    description: '未知名报错（单数）：附 known tools 清单',
    input: {
      schemas: [tool('bash')],
      order: ['ghost', '<unlisted-tools>'],
      knownNames: ['bash'],
    },
  },
  {
    family: 'tool-order',
    name: 'unknown-multiple',
    function: 'orderTools',
    description: '未知名报错（复数）：known tools 按码元名序',
    input: {
      schemas: [tool('todo_write'), tool('bash')],
      order: ['ghost', 'wraith', '<unlisted-tools>'],
      knownNames: ['todo_write', 'bash'],
    },
  },
  {
    family: 'tool-order',
    name: 'unknown-none-known',
    function: 'orderTools',
    description: '未知名报错且 known 为空 ⇒ known tools: (none)',
    input: { schemas: [], order: ['ghost', '<unlisted-tools>'], knownNames: [] },
  },
  {
    family: 'tool-order',
    name: 'known-but-absent',
    function: 'orderTools',
    description: 'known 有、schemas 无（被限制 / 没声明）⇒ 不报错且不出现',
    input: {
      schemas: [tool('bash')],
      order: ['restricted', '<unlisted-tools>'],
      knownNames: ['bash', 'restricted'],
    },
  },
  {
    family: 'tool-order',
    name: 'reserved-name',
    function: 'orderTools',
    description: 'provider 返回保留名 <unlisted-tools> ⇒ 报错（不论有没有配置序）',
    input: {
      schemas: [tool('<unlisted-tools>')],
      order: null,
      knownNames: ['<unlisted-tools>'],
    },
  },
  {
    family: 'tool-order',
    name: 'duplicate-names-stable',
    function: 'orderTools',
    description: '同名工具在无配置排序下保持收集序（稳定排序）',
    input: {
      schemas: [tool('dup', 'first'), tool('zeta'), tool('dup', 'second')],
      order: null,
      knownNames: ['dup', 'zeta'],
    },
  },
  {
    family: 'tool-order',
    name: 'duplicate-names-configured',
    function: 'orderTools',
    description: '同名工具在配置序列名处按收集序展开',
    input: {
      schemas: [tool('dup', 'first'), tool('zeta'), tool('dup', 'second')],
      order: ['dup', 'zeta', '<unlisted-tools>'],
      knownNames: ['dup', 'zeta'],
    },
  },
  {
    family: 'tool-order',
    name: 'validate-ok',
    function: 'validateToolOrder',
    description: 'validateToolOrder：合法形状（含 rest 项）原样回传',
    input: { order: ['write', '<unlisted-tools>', 'read'] },
  },
  {
    family: 'tool-order',
    name: 'validate-duplicate',
    function: 'validateToolOrder',
    description: 'validateToolOrder：重复名 ⇒ toolOrder lists "bash" more than once',
    input: { order: ['bash', '<unlisted-tools>', 'bash'] },
  },
  {
    family: 'tool-order',
    name: 'validate-missing-rest',
    function: 'validateToolOrder',
    description: 'validateToolOrder：缺 rest 项 ⇒ 报错',
    input: { order: ['write', 'read'] },
  },
  {
    family: 'tool-order',
    name: 'validate-empty',
    function: 'validateToolOrder',
    description: 'validateToolOrder：空数组 ⇒ 缺 rest 项',
    input: { order: [] },
  },
  {
    family: 'tool-order',
    name: 'validate-null',
    function: 'validateToolOrder',
    description: 'validateToolOrder：null ⇒ 未配置（输出 null）',
    input: { order: null },
  },
]

async function main() {
  // 用例表的 function 必须先对已知集合校验：拼错的函数名不能安静地变成一份 error 样本。
  const unknownFunctions = [...new Set(CASES.map((item) => item.function))].filter(
    (fn) => !GOLDEN_FUNCTIONS.has(fn),
  )
  if (unknownFunctions.length > 0) {
    console.error('FAIL generate: 用例表里有未知的 function：' + unknownFunctions.join(', '))
    process.exit(1)
  }
  const snapshot = ensureSnapshot()
  console.log((snapshot.reused ? 'snapshot 复用：' : 'snapshot 已按 pin 取好并校验 sha256：') + '.p1-ts-snapshot/（pin ' + PIN + '）')

  for (const family of FAMILIES) {
    rmSync(join(fixturesDir, family), { recursive: true, force: true })
    mkdirSync(join(fixturesDir, family), { recursive: true })
  }

  const samples = []
  const names = new Set()
  for (const item of CASES) {
    const sampleName = item.family + '/' + item.name
    if (names.has(sampleName)) throw new Error('duplicate sample name: ' + sampleName)
    names.add(sampleName)
    const expect = await runTs(item.function, item.input)
    const sample = {
      schema: SAMPLE_SCHEMA,
      function: item.function,
      name: sampleName,
      description: item.description,
      input: item.input,
      expect,
    }
    const path = sampleName + '.json'
    writeJson(join(fixturesDir, path), sample)
    const onDisk = Buffer.from(JSON.stringify(sample, null, 2) + '\n', 'utf8')
    samples.push({
      name: sampleName,
      path,
      function: item.function,
      encoding: 'utf8',
      sha256: sha256(onDisk),
      bytes: onDisk.length,
    })
    const kind = expect.error === undefined ? 'ok' : 'error'
    console.log('wrote ' + path + ' sha256=' + sha256(onDisk) + ' bytes=' + onDisk.length + ' (' + kind + ')')
  }

  const manifest = {
    schema: MANIFEST_SCHEMA,
    upstream: {
      baseline: PIN,
      sources: SOURCES.map((source) => ({
        path: source.path,
        sha256: source.sha256,
        appendedExport: source.appendedExport,
      })),
    },
    verdict: 'ts-verdict.json',
    rewriting:
      '样本与 manifest.json 由 scripts/p1/prompt-golden/run.sh 一起重写（generate 产样本、verify 写 ts-verdict.json）；' +
      '改样本必须重跑，manifest 变而 verdict 不变 → sha 门与评审都红。appendedExport 那行是 harness 在校验 pin 的 sha256 之后' +
      '追加到 index.ts 副本上的（上游没导出 ' + APPENDED_EXPORT + '）。',
    samples,
  }
  writeJson(join(fixturesDir, 'manifest.json'), manifest)
  console.log('manifest.json 已重写：' + samples.length + ' 份样本（families: ' + FAMILIES.join(' / ') + '）')
}

main().catch((error) => {
  console.error('FAIL generate: ' + (error instanceof Error ? error.stack ?? error.message : String(error)))
  process.exit(1)
})
