//! Bounded raster preview, never an HTML/SVG or arbitrary-file serving endpoint.
use super::*;
pub const IMAGE_LIMIT: u64 = 8 * 1024 * 1024;
impl Root {
    pub fn image(&self, path: &str) -> Result<(Vec<u8>, &'static str)> {
        if path == "server.properties" { return Err(Error(403, "配置文件仅支持文本查看")); }
        let mut file = self.open_view(path)?;
        let (bytes, _) = read_stable_limit(&mut file, IMAGE_LIMIT, "图片超过8MiB")?;
        let mime = raster(&bytes).ok_or(Error(415, "图片格式、尺寸或帧数不支持预览"))?;
        Ok((bytes, mime))
    }
}
fn be32(b: &[u8]) -> Option<u32> { Some(u32::from_be_bytes(b.get(..4)?.try_into().ok()?)) }
fn le16(b: &[u8]) -> Option<u32> { Some(u16::from_le_bytes(b.get(..2)?.try_into().ok()?) as u32) }
fn le24(b: &[u8]) -> Option<u32> { Some(*b.first()? as u32 | (*b.get(1)? as u32) << 8 | (*b.get(2)? as u32) << 16) }
fn dimensions(w: u32, h: u32, frames: u32) -> bool {
    w > 0 && h > 0 && w <= 8192 && h <= 8192 && frames > 0 && frames <= 128
        && w as u64 * h as u64 <= 16_777_216
        && w as u64 * h as u64 * frames as u64 <= 33_554_432
}
// Header/container limits, not a complete codec validator. Browser decode errors
// are handled in the information pane. No server-side decompression is performed.
fn raster(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") && b.get(8..16)? == b"\0\0\0\rIHDR" {
        let w = be32(b.get(16..)?)?; let h = be32(b.get(20..)?)?;
        let (mut p, mut declared, mut frames) = (8usize, 1u32, 0u32);
        while p + 12 <= b.len() {
            let size = be32(&b[p..])? as usize;
            let end = p.checked_add(12)?.checked_add(size)?;
            if end > b.len() { return None; }
            match &b[p + 4..p + 8] {
                b"acTL" if size == 8 => declared = be32(&b[p + 8..])?,
                b"fcTL" => frames += 1,
                b"IEND" => return dimensions(w, h, declared.max(frames)).then_some("image/png"),
                _ => {}
            }
            if !dimensions(w, h, declared.max(frames)) { return None; }
            p = end;
        }
        return None;
    }
    if b.starts_with(b"\xff\xd8") {
        let mut p = 2;
        while p < b.len() {
            if *b.get(p)? != 0xff { return None; }
            while b.get(p) == Some(&0xff) { p += 1; }
            let marker = *b.get(p)?; p += 1;
            if marker == 0xda || marker == 0xd9 { return None; }
            if marker == 1 || (0xd0..=0xd7).contains(&marker) { continue; }
            let size = u16::from_be_bytes(b.get(p..p + 2)?.try_into().ok()?) as usize;
            if size < 2 || p.checked_add(size)? > b.len() { return None; }
            if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
                if size < 8 { return None; }
                let h = u16::from_be_bytes(b[p + 3..p + 5].try_into().ok()?) as u32;
                let w = u16::from_be_bytes(b[p + 5..p + 7].try_into().ok()?) as u32;
                return dimensions(w, h, 1).then_some("image/jpeg");
            }
            p += size;
        }
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        let w = le16(b.get(6..)?)?; let h = le16(b.get(8..)?)?;
        let packed = *b.get(10)?;
        let mut p = 13 + if packed & 0x80 != 0 { 3usize << ((packed & 7) + 1) } else { 0 };
        let mut frames = 0;
        loop {
            match *b.get(p)? {
                0x3b => return dimensions(w, h, frames).then_some("image/gif"),
                0x21 => { p += 2; skip_blocks(b, &mut p)?; }
                0x2c => {
                    p += 1;
                    let x = le16(b.get(p..)?)?; let y = le16(b.get(p + 2..)?)?;
                    let fw = le16(b.get(p + 4..)?)?; let fh = le16(b.get(p + 6..)?)?;
                    if fw == 0 || fh == 0 || x + fw > w || y + fh > h { return None; }
                    let flags = *b.get(p + 8)?;
                    p += 9 + if flags & 0x80 != 0 { 3usize << ((flags & 7) + 1) } else { 0 };
                    p += 1; // LZW minimum code size; decoding belongs to the browser.
                    skip_blocks(b, &mut p)?;
                    frames += 1;
                    if !dimensions(w, h, frames) { return None; }
                }
                _ => return None,
            }
        }
    }
    if b.starts_with(b"RIFF") && b.get(8..12)? == b"WEBP" {
        let (w, h) = match b.get(12..16)? {
            b"VP8 " if b.get(23..26)? == b"\x9d\x01\x2a" => (le16(b.get(26..)?)? & 0x3fff, le16(b.get(28..)?)? & 0x3fff),
            b"VP8L" if *b.get(20)? == 0x2f => {
                let bits = u32::from_le_bytes(b.get(21..25)?.try_into().ok()?);
                ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            // Animated WebP is intentionally left as file information for now.
            b"VP8X" if *b.get(20)? & 2 == 0 => (le24(b.get(24..)?)? + 1, le24(b.get(27..)?)? + 1),
            _ => return None,
        };
        return dimensions(w, h, 1).then_some("image/webp");
    }
    None
}
fn skip_blocks(b: &[u8], p: &mut usize) -> Option<()> {
    loop {
        let size = *b.get(*p)? as usize; *p += 1;
        if size == 0 { return Some(()); }
        *p = p.checked_add(size)?;
        if *p > b.len() { return None; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raster_headers_and_budgets() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\0\0\0\0\0\0\0\0IEND\0\0\0\0".to_vec();
        assert_eq!(raster(&png), Some("image/png"));
        png[16..20].copy_from_slice(&100_000u32.to_be_bytes()); assert_eq!(raster(&png), None);
        let jpeg = b"\xff\xd8\xff\xc0\0\x0b\x08\0\x01\0\x01\x01\x01\x11\0";
        assert_eq!(raster(jpeg), Some("image/jpeg"));
        let gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x21\xf9\x04\x01\0\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b";
        assert_eq!(raster(gif), Some("image/gif"));
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        assert_eq!(raster(&webp), Some("image/webp")); webp[20] = 2; assert_eq!(raster(&webp), None);
        assert!(!dimensions(8192, 8192, 1)); assert!(!dimensions(1000, 1000, 128));
        for bytes in [b"<svg onload='bad'/>".as_slice(), b"<html>bad</html>", b"GIF89a", b"RIFF", b"\xff\xd8\xff"] { assert_eq!(raster(bytes), None); }
        for bytes in [&png[..], &jpeg[..], &gif[..], &webp[..]] {
            for size in 0..bytes.len() { let _ = raster(&bytes[..size]); }
        }
    }
}
