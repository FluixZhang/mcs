use super::*;
use crate::instance_files::nbt::Edit;

mod structural;

fn fresh_payload(kind: u8, value: Option<&str>) -> Result<Vec<u8>> {
    let value = value.unwrap_or("");
    let bad = |_| Error(400, "整数格式错误或超出标签范围");
    let bad_float = |_| Error(400, "浮点数格式错误");
    let bytes = match kind {
        1 => value.parse::<i8>().map_err(bad)?.to_be_bytes().to_vec(),
        2 => value.parse::<i16>().map_err(bad)?.to_be_bytes().to_vec(),
        3 => value.parse::<i32>().map_err(bad)?.to_be_bytes().to_vec(),
        4 => value.parse::<i64>().map_err(bad)?.to_be_bytes().to_vec(),
        5 => {
            let n = value.parse::<f32>().map_err(bad_float)?;
            if !n.is_finite() {
                return Err(Error(400, "仅支持有限浮点数"));
            }
            n.to_be_bytes().to_vec()
        }
        6 => {
            let n = value.parse::<f64>().map_err(bad_float)?;
            if !n.is_finite() {
                return Err(Error(400, "仅支持有限浮点数"));
            }
            n.to_be_bytes().to_vec()
        }
        8 => modified_utf8(value)?,
        7 | 11 | 12 if value.is_empty() => vec![0; 4],
        9 if value.is_empty() => vec![0; 5],
        10 if value.is_empty() => vec![0],
        _ => return Err(Error(400, "只能编辑标量标签或数值元素")),
    };
    Ok(bytes)
}

// DataOutput.writeUTF encodes UTF-16 code units, not Unicode scalar values.
fn modified_utf8(s: &str) -> Result<Vec<u8>> {
    let mut out = vec![0, 0];
    for u in s.encode_utf16() {
        match u {
            1..=127 => out.push(u as u8),
            0..=2047 => out.extend([0xc0 | (u >> 6) as u8, 0x80 | (u & 63) as u8]),
            _ => out.extend([
                0xe0 | (u >> 12) as u8,
                0x80 | ((u >> 6) & 63) as u8,
                0x80 | (u & 63) as u8,
            ]),
        }
    }
    let len = u16::try_from(out.len() - 2).map_err(|_| Error(413, "字符串超过 NBT 编码限制"))?;
    out[..2].copy_from_slice(&len.to_be_bytes());
    Ok(out)
}
