//! P1-02 / T8 的夹具：三向交换的样本路径、Rust 追加写出（期望输出的冻结 / 比对）、manifest 读取与
//! 一份只给测试用的 sha256（不引依赖：dsh-core 的依赖面被依赖门钉死，测试也不加 crate）。

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use dsh_core::session::{SessionEvent, SessionHeader};
use dsh_core::session_persistence::{
    SessionAccess, SessionPersistence, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use serde_json::{json, Value};

use super::runtime::block_on;

/// fixtures/p1-02 的绝对路径（由 crate 根算，测试从任意工作目录跑都一样）。
pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("p1-02")
}

/// 读一份样本 / 期望输出的字节（必须存在）。
pub fn fixture_bytes(rel: &str) -> Vec<u8> {
    let path = fixtures_dir().join(rel);
    fs::read(&path).unwrap_or_else(|err| panic!("fixture {} must exist: {err}", path.display()))
}

/// 冻结 / 比对一份 Rust 期望输出：设了 `P1_02_FREEZE` 就把重算出来的字节落回 fixtures
/// （只在冻结时写；其余时候只读），返回仓内那一份字节交给调用方 assert 相等。
pub fn freeze_or_read(rel: &str, produced: &[u8]) -> Vec<u8> {
    let path = fixtures_dir().join(rel);
    if std::env::var_os("P1_02_FREEZE").is_some() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("the fixture directory");
        }
        fs::write(&path, produced).expect("freeze the expected output");
    }
    fs::read(&path).unwrap_or_else(|err| {
        panic!(
            "expected output {} must exist (P1_02_FREEZE=1 cargo test ... 冻结): {err}",
            path.display()
        )
    })
}

/// 两份 Rust 追加的固定事件（接在 TS 样本的 211 条之后：`turn/start` 第 30 轮 + 一条用户消息）。
///
/// 固定 `seq`（211 / 212）与固定 `time`；期望输出一旦冻结就由 sha 看住。
pub fn appended_events() -> Vec<Value> {
    vec![
        json!({
            "type": "turn/start",
            "data": { "turn": 30 },
            "seq": 211,
            "time": 1_787_472_000_211u64,
        }),
        json!({
            "type": "user/message",
            "data": super::user_data("preview-user-30", "Rust appended turn 30."),
            "surfaceOp": "append",
            "seq": 212,
            "time": 1_787_472_000_212u64,
        }),
    ]
}

/// 把 `appended_events()` 接进一份 TS 样本：落盘 → `open(Write)` → `append` → `flush` → 读回整份字节。
///
/// 样本的字节必须**原样保留在前缀**（Rust 写面是追加，不重编 TS 写过的行）。
pub fn append_to_sample(
    name: &str,
    sample: &[u8],
    compression: JsonlCompression,
    header: &SessionHeader,
) -> Vec<u8> {
    let root = super::jsonl::temp_root(&format!("exchange-{name}"));
    let path = super::jsonl::log_path(&root, header, compression);
    fs::create_dir_all(path.parent().expect("the session directory")).expect("session dir");
    fs::write(&path, sample).expect("plant the sample");

    let backend =
        JsonlSessionPersistence::new(JsonlConfig::new(&root).with_compression(compression));
    let events: Vec<Rc<SessionEvent>> = appended_events()
        .iter()
        .enumerate()
        .map(|(offset, value)| {
            Rc::new(
                SessionEvent::from_json(value, 211 + offset).unwrap_or_else(|err| {
                    panic!("appended event {} must be valid: {err}", 211 + offset)
                }),
            )
        })
        .collect();
    let handle = block_on(backend.open(
        &header.id,
        SessionAccess::Write,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Write) on the sample");
    block_on(handle.append(events, None)).expect("append the two fixed events");
    block_on(handle.flush(None)).expect("flush the append");
    let bytes = fs::read(&path).expect("read the appended artifact");
    block_on(handle.close()).expect("close the write handle");
    drop(backend);
    fs::remove_dir_all(&root).expect("clean the temp root");
    bytes
}

/// manifest.json 的样本条目（按 name 找）。
pub fn manifest_sample(name: &str) -> Value {
    manifest()["samples"]
        .as_array()
        .expect("manifest.samples")
        .iter()
        .find(|sample| sample["name"] == name)
        .unwrap_or_else(|| panic!("manifest must list sample {name}"))
        .clone()
}

/// manifest.json 整份。
pub fn manifest() -> Value {
    let path = fixtures_dir().join("manifest.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|err| panic!("manifest must exist: {err}"));
    serde_json::from_str(&text).expect("manifest.json is valid JSON")
}

/// ts-verdict.json 整份（TS 判官离线产出的读回判定）。
pub fn verdict() -> Value {
    let path = fixtures_dir().join("ts-verdict.json");
    let text =
        fs::read_to_string(&path).unwrap_or_else(|err| panic!("ts-verdict.json must exist: {err}"));
    serde_json::from_str(&text).expect("ts-verdict.json is valid JSON")
}

/// fixtures 目录下**除了清单 / 判定 / README** 之外的全部文件（相对路径，排序）。
///
/// 「样本多出」的判据：manifest 列的文件集合必须恰好等于这一个集合。
pub fn sample_files() -> Vec<String> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap_or_else(|err| panic!("read {}: {err}", dir.display()))
            .map(|entry| entry.expect("a directory entry").path())
            .collect();
        entries.sort();
        for entry in entries {
            if entry.is_dir() {
                walk(&entry, base, out);
            } else {
                let rel = entry
                    .strip_prefix(base)
                    .expect("a path under the fixtures root")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(rel);
            }
        }
    }
    let base = fixtures_dir();
    let mut out = Vec::new();
    walk(&base, &base, &mut out);
    out.retain(|rel| rel != "manifest.json" && rel != "ts-verdict.json" && rel != "README.md");
    out.sort();
    out
}

/// SHA-256（FIPS 180-4）：只给测试用的一小份实现（不引 sha2：dsh-core 的依赖面被依赖门钉死）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let mut message = bytes.to_vec();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (index, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[index] = u32::from_be_bytes(*word);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut out = String::new();
    for word in state {
        out.push_str(&format!("{word:08x}"));
    }
    out
}
