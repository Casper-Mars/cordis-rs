// P1-02 三向交换（离线 TS 判官）的公用件：行的拆 / 解 / 编、zstd 帧、sha 与两条校验入口。
// 只依赖 pin 住的 codec（经 hook.mjs 解析）与 node 内建模块（node:zlib 的 zstd）。
import { createHash } from 'node:crypto'
import { zstdCompressSync, constants as zlibConstants } from 'node:zlib'
import {
  releasedV4SessionFormatCodec,
  assertV4RowAdmission,
  assertReleasedV4Relationships,
} from '@deepseek-ai/dsh-session-format-v3-to-v4'

/** 每帧带内容校验和（与 Rust 侧 ZSTD_c_checksumFlag = 1 同口径）。 */
export const ZSTD_CHECKSUM_PARAMS = { params: { [zlibConstants.ZSTD_c_checksumFlag]: 1 } }

export function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex')
}

/** 把一份不压缩档文本拆成行（必须以换行结束；空行算坏行）。 */
export function splitRows(text) {
  if (!text.endsWith('\n')) throw new Error('a session log must end with a newline')
  const rows = text.slice(0, -1).split('\n')
  if (rows.some((row) => row.length === 0)) throw new Error('a session log must not carry empty rows')
  return rows
}

/** 解析一份不压缩档：header + 严格解码的 events（不吞错、不截尾）。 */
export function decodeArtifact(text) {
  const rows = splitRows(text)
  const headerRow = JSON.parse(rows[0])
  const header = releasedV4SessionFormatCodec.decodeHeader(headerRow)
  const events = []
  const decoder = releasedV4SessionFormatCodec.createDecoder(headerRow, 'strict')
  const noRuns = () => {
    throw new Error('a v4 sample must not carry compact runs')
  }
  for (const row of rows.slice(1)) {
    const parsed = JSON.parse(row)
    decoder.decodeRow(parsed, { emitEvent: (event) => events.push(event), emitRun: noRuns })
  }
  const inheritedEventCount = decoder.finish({ emitEvent: () => noRuns(), emitRun: noRuns })
  return { header, events, inheritedEventCount, rows }
}

/** 用 pin 的 codec 编一份不压缩档（header 行 + 事件行，逐行 JSON + 换行）。 */
export function encodeArtifact(header, events) {
  const rows = [JSON.stringify(releasedV4SessionFormatCodec.encodeHeader(header, 0))]
  for (const event of events) {
    rows.push(JSON.stringify(releasedV4SessionFormatCodec.encodeEvent(event)))
  }
  return rows.join('\n') + '\n'
}

/** 一个独立可解码、带内容校验和的 zstd 帧。 */
export function zstdFrame(plaintext) {
  return zstdCompressSync(Buffer.from(plaintext, 'utf8'), ZSTD_CHECKSUM_PARAMS)
}

/**
 * zstd 帧串结构扫描（magic / 描述符 / 帧头剩余 / 块头 / 校验和；EOF 断在帧中记 tornStart）。
 * 返回每个帧的起点、终点与描述符里的 ChecksumFlag。
 */
export function scanZstdFrames(bytes) {
  const frames = []
  let offset = 0
  while (offset < bytes.length) {
    const start = offset
    if (bytes.length - offset < 4) return { frames, tornStart: start }
    if (bytes.readUInt32LE(offset) !== 0xfd2fb528) throw new Error('invalid Zstandard frame magic at byte ' + offset)
    offset += 4
    if (offset === bytes.length) return { frames, tornStart: start }
    const descriptor = bytes[offset]
    offset += 1
    if ((descriptor & 0x18) !== 0) throw new Error('reserved frame-header bit at byte ' + (offset - 1))
    const contentSizeFlag = descriptor >> 6
    const singleSegment = (descriptor & 0x20) !== 0
    const checksum = (descriptor & 0x04) !== 0
    const dictionaryFlag = descriptor & 0x03
    const dictionaryBytes = dictionaryFlag === 3 ? 4 : dictionaryFlag
    const contentSizeBytes = contentSizeFlag === 0 ? (singleSegment ? 1 : 0) : 1 << contentSizeFlag
    const headerBytes = (singleSegment ? 0 : 1) + dictionaryBytes + contentSizeBytes
    if (bytes.length - offset < headerBytes) return { frames, tornStart: start }
    offset += headerBytes
    for (;;) {
      if (bytes.length - offset < 3) return { frames, tornStart: start }
      const block = bytes[offset] | (bytes[offset + 1] << 8) | (bytes[offset + 2] << 16)
      offset += 3
      const last = (block & 1) === 1
      const type = (block >> 1) & 3
      const size = block >> 3
      if (type === 3) throw new Error('reserved block type at byte ' + (offset - 3))
      const payload = type === 1 ? 1 : size
      if (bytes.length - offset < payload) return { frames, tornStart: start }
      offset += payload
      if (last) break
    }
    if (checksum) {
      if (bytes.length - offset < 4) return { frames, tornStart: start }
      offset += 4
    }
    frames.push({ start, end: offset, checksum })
  }
  return { frames, tornStart: null }
}

/** 对每一条落盘行跑 V4 行准入（developer / source / retired syntax / 消息形状）。 */
export function assertRowAdmission(rows) {
  for (const row of rows.slice(1)) assertV4RowAdmission(JSON.parse(row))
}

/** 跑 V4 关系账本（已知类型集 = 样本里出现过的类型；样本不含未知类型）。 */
export function assertRelationships(header, events, inheritedEventCount) {
  const known = new Set(events.map((event) => event.type))
  assertReleasedV4Relationships({ header, inheritedEventCount, events }, known)
}
