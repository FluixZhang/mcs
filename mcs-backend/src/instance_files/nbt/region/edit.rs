use super::*;
use std::io::Cursor;

impl Region {
    /// The caller holds a complete, size-bounded copy. Never relocate chunks or modify
    /// the live file. Only the selected record, timestamp, and any missing trailing
    /// zero-padding of an unpadded final 4 KiB sector differ in the replacement.
    pub(in crate::instance_files::nbt) fn replace_inline(bytes: &mut Vec<u8>, slot: usize,
        codec: u8, payload: &[u8], max_size: u64, cancel: &AtomicBool, started: Instant) -> Result<()> {
        let original_len = bytes.len() as u64;
        if original_len < 8192 { return Err(Error(415, "区域文件缺少完整 8 KiB 索引")); }
        let aligned_len = original_len
            .checked_next_multiple_of(4096)
            .ok_or(Error(413, "区域文件超过编辑大小限制"))?;
        if aligned_len > max_size { return Err(Error(413, "区域文件超过 64 MiB 编辑限制")); }
        let region = Self::read(&mut Cursor::new(bytes.as_slice()), original_len, cancel, started)?;
        for s in &region.slots {
            if let Some(problem) = s.problem { return Err(Error(415, problem)); }
            let pos = (s.offset * 4096) as usize;
            if (pos as u64).checked_add(5).is_none_or(|end| end > original_len) {
                return Err(Error(415, "含不支持或损坏的区块记录，拒绝写入"));
            }
            let len = u64::from(word(&bytes[pos..pos + 4]));
            let scheme = bytes[pos + 4];
            let external = scheme & 128 != 0;
            let base_codec = scheme & 127;
            let valid_record = if external {
                len == 1 && (1..=4).contains(&base_codec)
            } else {
                len >= 1
                    && len + 4 <= s.sectors * 4096
                    && (1..=4).contains(&base_codec)
                    && (pos as u64).checked_add(4 + len).is_some_and(|end| end <= original_len)
            };
            if !valid_record {
                return Err(Error(415, "含不支持或损坏的区块记录，拒绝写入"));
            }
        }
        let s = region.slots.iter().find(|s| s.slot == slot).ok_or(Error(409, "区块槽位已变化"))?;
        let pos = (s.offset * 4096) as usize;
        let allocated = (s.sectors * 4096) as usize;
        if bytes[pos + 4] != codec { return Err(Error(409, "区块压缩格式已变化")); }
        if payload.len() + 5 > allocated { return Err(Error(413, "编辑结果超过原有扇区分配")); }
        if bytes.len() < aligned_len as usize {
            bytes.resize(aligned_len as usize, 0);
        }
        bytes[pos..pos+4].copy_from_slice(&(1 + payload.len() as u32).to_be_bytes());
        bytes[pos+5..pos+5+payload.len()].copy_from_slice(payload);
        bytes[pos+5+payload.len()..pos+allocated].fill(0);
        let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error(500, "系统时间异常"))?.as_secs();
        let stamp = u32::try_from(seconds).map_err(|_| Error(500, "区块时间戳超出范围"))?;
        let offset = 4096 + slot * 4;
        bytes[offset..offset+4].copy_from_slice(&stamp.to_be_bytes());
        Ok(())
    }
}
