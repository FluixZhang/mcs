//! Java NBT edits retain raw/gzip/zlib format and all unrelated decoded bytes.
//! A region must be sector-aligned and at most 64 MiB (the API's backup budget
//! can be lower). Only existing inline chunks are writable: no external .mcc,
//! LZ4, overlapping/broken allocations, chunk relocation, or sector growth.
//! Replacements that do not fit are refused without writing to disk.
use super::*;
use flate2::{write::{GzEncoder, ZlibEncoder}, Compression};
use std::io::Write;

/// A node id is meaningful only in its originating snapshot. Numeric virtual
/// children use their indexed container id plus absolute element position.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub path: String,
    pub expected_revision: String,
    pub snapshot: String,
    pub node: usize,
    pub index: Option<usize>,
    pub tag: Option<String>,
    pub value: Option<String>,
    pub op: Option<String>,
    pub name: Option<String>,
    pub at: Option<usize>,
    pub source_node: Option<usize>,
    pub source_index: Option<usize>,
}
const REGION_EDIT_LIMIT: u64 = 64 * 1024 * 1024;

impl Root {
    /// Prepare a replacement only. The caller must authorize the path, acquire
    /// the stopped-instance mutation lease, and recheck the revision at commit.
    pub fn prepare_nbt_edit(&self, edit: &Edit, cancel: &AtomicBool, started: Instant) -> Result<Vec<u8>> {
        super::super::valid(&edit.path)?;
        check(cancel, started)?;
        if edit.path.rsplit('.').next().is_some_and(|ext| ext.eq_ignore_ascii_case("mcc")) {
            return Err(Error(415, "外置区块只读"));
        }
        if edit.expected_revision.is_empty() || edit.snapshot.is_empty() { return Err(Error(428, "需要版本和快照")); }
        if edit.expected_revision.len() > 128 || edit.snapshot.len() > 128 || edit.tag.as_ref().is_some_and(|t| t.len() > 16) {
            return Err(Error(400, "编辑参数无效"));
        }
        if [&edit.name, &edit.value].into_iter().flatten().any(|v| v.len() > u16::MAX as usize) { return Err(Error(413, "编辑值过大")); }
        let query = Query { path: edit.path.clone(), snapshot: Some(edit.snapshot.clone()), ..Default::default() };
        let snapshot = cached(self, &query)?;
        snapshot.verify(self, &edit.expected_revision)?;
        let Data::Nbt(doc) = &snapshot.data else { return Err(Error(400, "请先选择区块节点")); };
        let codec = match snapshot.metadata["compression"].as_str() {
            Some("GZip") => 1, Some("zlib") => 2, Some("none") => 3,
            _ => return Err(Error(415, "不支持该压缩格式")),
        };
        if is_region(&edit.path) {
            if snapshot.size > REGION_EDIT_LIMIT { return Err(Error(413, "区域文件超过 64 MiB 编辑限制")); }
            if snapshot.metadata["chunk"]["external"] != false { return Err(Error(415, "外置区块只读")); }
        }
        let bytes = doc.edited_bytes(edit, cancel, started)?;
        let encoded = match codec {
            1 => {
                let mut w = GzEncoder::new(Vec::new(), Compression::default());
                compress(&mut w, &bytes, cancel, started)?;
                w.finish()?
            }
            2 => {
                let mut w = ZlibEncoder::new(Vec::new(), Compression::default());
                compress(&mut w, &bytes, cancel, started)?;
                w.finish()?
            }
            _ => bytes,
        };
        if encoded.len() as u64 > INPUT_LIMIT { return Err(Error(413, "编辑后的 NBT 超过输入限制")); }
        check(cancel, started)?;
        let out = if is_region(&edit.path) {
            let slot = snapshot.metadata["chunk"]["slot"].as_u64().ok_or(Error(400, "需要区块快照"))? as usize;
            let mut file = self.check(&edit.path, &edit.expected_revision, false)?;
            let (mut full, _) = read_stable_limit(&mut file, REGION_EDIT_LIMIT, "区域文件超过编辑大小限制")?;
            region::Region::replace_inline(&mut full, slot, codec, &encoded, REGION_EDIT_LIMIT, cancel, started)?;
            full
        } else { encoded };
        snapshot.verify(self, &edit.expected_revision)?;
        check(cancel, started)?;
        Ok(out)
    }
}
fn compress(w: &mut impl Write, bytes: &[u8], cancel: &AtomicBool, started: Instant) -> Result<()> {
    for chunk in bytes.chunks(65536) { check(cancel, started)?; w.write_all(chunk)?; }
    Ok(())
}
