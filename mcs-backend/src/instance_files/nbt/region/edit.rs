use super::*;
use std::io::Cursor;

impl Region {
    /// The caller holds a complete, size-bounded copy. Never relocate chunks or modify
    /// the live file. Only the selected record and timestamp differ in the replacement.
    pub(in crate::instance_files::nbt) fn replace_inline(bytes: &mut [u8], slot: usize,
        codec: u8, payload: &[u8], cancel: &AtomicBool, started: Instant) -> Result<()> {
        if bytes.len() % 4096 != 0 { return Err(Error(415, "区域文件长度未对齐扇区")); }
        let region = Self::read(&mut Cursor::new(&*bytes), bytes.len() as u64, cancel, started)?;
        for s in &region.slots {
            if let Some(problem) = s.problem { return Err(Error(415, problem)); }
            let pos = (s.offset * 4096) as usize;
            let len = u64::from(word(&bytes[pos..pos + 4]));
            let scheme = bytes[pos + 4];
            if len < 1 || len + 4 > s.sectors * 4096 || !(1..=3).contains(&scheme) {
                return Err(Error(415, "含不支持或损坏的区块记录，拒绝写入"));
            }
        }
        let s = region.slots.iter().find(|s| s.slot == slot).ok_or(Error(409, "区块槽位已变化"))?;
        let pos = (s.offset * 4096) as usize;
        if bytes[pos + 4] != codec { return Err(Error(409, "区块压缩格式已变化")); }
        if payload.len() + 5 > (s.sectors * 4096) as usize { return Err(Error(413, "编辑结果超过原有扇区分配")); }
        bytes[pos..pos+4].copy_from_slice(&(1 + payload.len() as u32).to_be_bytes());
        bytes[pos+5..pos+5+payload.len()].copy_from_slice(payload);
        let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error(500, "系统时间异常"))?.as_secs();
        let stamp = u32::try_from(seconds).map_err(|_| Error(500, "区块时间戳超出范围"))?;
        let offset = 4096 + slot * 4;
        bytes[offset..offset+4].copy_from_slice(&stamp.to_be_bytes());
        Ok(())
    }
}
