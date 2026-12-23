//! 测试用合法 WebAssembly component 字节：component 头 + custom section 携带标签。

pub fn tag_component(tag: &[u8]) -> Vec<u8> {
    let mut name = b"cordis.".to_vec();
    name.extend_from_slice(tag);
    let mut content = vec![name.len() as u8];
    content.extend_from_slice(&name);
    let mut out = b"\0asm\x0d\x00\x01\x00".to_vec();
    out.push(0);
    out.push(content.len() as u8);
    out.extend_from_slice(&content);
    out
}
