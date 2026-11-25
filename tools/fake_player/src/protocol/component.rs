//! Locate the first (message) component of DisguisedChat. Do not match the
//! sender/target metadata after it. A tell may be encoded as a string or as a
//! compound/list of styled text. We only walk tag lengths, without building a tree.
use super::{field, invalid, read_string, take, Version};
use std::io;

fn nbt_string(data: &mut &[u8]) -> io::Result<()> {
    let len = u16::from_be_bytes(field(data)?);
    take(data, usize::from(len))?;
    Ok(())
}
fn count(data: &mut &[u8]) -> io::Result<usize> {
    usize::try_from(i32::from_be_bytes(field(data)?)).map_err(|_| invalid("negative NBT count"))
}
fn skip(data: &mut &[u8], tag: u8, depth: u8) -> io::Result<()> {
    if depth > 32 {
        return Err(invalid("deep chat component"));
    }
    let bytes = match tag {
        1 => 1,
        2 => 2,
        3 | 5 => 4,
        4 | 6 => 8,
        7 | 11 | 12 => {
            let width = match tag {
                7 => 1,
                11 => 4,
                _ => 8,
            };
            count(data)?
                .checked_mul(width)
                .ok_or_else(|| invalid("oversized NBT array"))?
        }
        8 => return nbt_string(data),
        9 => {
            let [item] = field(data)?;
            let len = count(data)?;
            // Every non-End value consumes at least a byte (also empty compounds).
            if len > data.len() {
                return Err(invalid("oversized NBT list"));
            }
            for _ in 0..len {
                skip(data, item, depth + 1)?;
            }
            return Ok(());
        }
        10 => loop {
            let [item] = field(data)?;
            if item == 0 {
                return Ok(());
            }
            nbt_string(data)?;
            skip(data, item, depth + 1)?;
        },
        _ => return Err(invalid("invalid chat component tag")),
    };
    take(data, bytes)?;
    Ok(())
}
pub(super) fn message(version: Version, mut data: &[u8]) -> io::Result<&[u8]> {
    if version.number() <= 764 {
        return read_string(&mut data, 262144);
    }
    let start = data;
    let [tag] = field(&mut data)?;
    skip(&mut data, tag, 0)?;
    Ok(&start[..start.len() - data.len()])
}
