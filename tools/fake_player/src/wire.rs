//! Uncompressed, length-prefixed game packets. Never retain world/chunk data.
use crate::{invalid, protocol::Packet};
use std::io::{self, Read, Write};

pub const FRAME_LIMIT: usize = 1 << 21;

pub fn varint(out: &mut Vec<u8>, n: i32) {
    let mut n = n as u32;
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

pub fn string(out: &mut Vec<u8>, s: &str) {
    varint(out, s.len() as i32);
    out.extend_from_slice(s.as_bytes());
}

pub fn read_varint(r: &mut impl Read) -> io::Result<i32> {
    let mut n = 0u32;
    for shift in (0..35).step_by(7) {
        let mut b = [0];
        r.read_exact(&mut b)?;
        if shift == 28 && b[0] > 15 {
            break;
        }
        n |= u32::from(b[0] & 127) << shift;
        if b[0] < 128 {
            return Ok(n as i32);
        }
    }
    Err(invalid("malformed VarInt"))
}

pub fn read_frame(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let len = read_varint(r)? as usize;
    if !(1..=FRAME_LIMIT).contains(&len) {
        return Err(invalid("unexpected packet length"));
    }
    let mut data = vec![0; len];
    r.read_exact(&mut data)?;
    Ok(data)
}

pub fn send(w: &mut impl Write, (id, data): Packet) -> io::Result<()> {
    let mut header = Vec::with_capacity(10);
    let mut kind = Vec::with_capacity(5);
    varint(&mut kind, id);
    let len = kind.len() + data.len();
    if len > FRAME_LIMIT {
        return Err(invalid("outbound packet too long"));
    }
    varint(&mut header, len as i32);
    header.extend(kind);
    w.write_all(&header)?;
    w.write_all(&data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_boundaries() {
        for n in [0, 127, 128, 65535, i32::MAX, i32::MIN, -1] {
            let mut data = Vec::new();
            varint(&mut data, n);
            assert_eq!(read_varint(&mut data.as_slice()).unwrap(), n);
        }
        assert!(read_varint(&mut &[0x80; 5][..]).is_err());
        assert!(read_varint(&mut &[255, 255, 255, 255, 16][..]).is_err());
    }

    #[test]
    fn rejects_bad_lengths_before_reading_body() {
        for n in [0, -1, FRAME_LIMIT as i32 + 1] {
            let mut data = Vec::new();
            varint(&mut data, n);
            assert_eq!(
                read_frame(&mut data.as_slice()).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}
