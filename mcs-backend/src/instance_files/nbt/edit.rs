//! Java NBT edits retain raw/gzip/zlib format and all unrelated decoded bytes.
//! A region must be at most 64 MiB (the API's backup budget can be lower).
//! Inline chunks are replaced in-place without relocation or sector growth;
//! external `.mcc` chunks atomically replace their companion `.mcc` file after
//! verifying both region and external revisions.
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
    #[serde(default)]
    pub node: usize,
    pub chunk: Option<usize>,
    pub index: Option<usize>,
    pub tag: Option<String>,
    pub value: Option<String>,
    pub op: Option<String>,
    pub name: Option<String>,
    pub at: Option<usize>,
    pub source_node: Option<usize>,
    pub source_index: Option<usize>,
}
pub(crate) struct PreparedNbtEdit {
    pub target_path: String,
    pub target_revision: String,
    pub bytes: Vec<u8>,
    pub remove_external: Option<String>,
}
const REGION_EDIT_LIMIT: u64 = 64 * 1024 * 1024;

fn external_source(snapshot: &Snapshot) -> Result<(String, String)> {
    let expected = region::external_chunk_path(&snapshot.path, &snapshot.metadata["chunk"])
        .ok_or(Error(415, "外置区块路径无效"))?;
    snapshot
        .sources
        .iter()
        .find(|(path, _)| path == &expected)
        .cloned()
        .ok_or(Error(409, "外置区块快照缺少源文件版本，请重新读取"))
}

impl Root {
    /// Validate path authorization and return the size of the concrete file that
    /// will be backed up (the `.mcc` companion for external chunks, else `edit.path`).
    pub fn nbt_edit_backup_reserve(&self, edit: &Edit, world: bool) -> Result<u64> {
        self.authorize_editor(&edit.path, world)?;
        if is_region(&edit.path) && !edit.snapshot.is_empty() && !edit.expected_revision.is_empty() {
            let query = Query {
                path: edit.path.clone(),
                snapshot: Some(edit.snapshot.clone()),
                ..Default::default()
            };
            if let Ok(snapshot) = cached(self, &query) {
                if snapshot.metadata["chunk"]["external"] == true {
                    snapshot.verify(self, &edit.expected_revision)?;
                    let (ext_path, ext_rev) = external_source(&snapshot)?;
                    self.authorize_editor(&ext_path, world)?;
                    return Ok(self.check(&ext_path, &ext_rev, false)?.metadata()?.len());
                }
            }
        }
        Ok(self.check(&edit.path, &edit.expected_revision, false)?.metadata()?.len())
    }

    /// Prepare a replacement only. The caller must authorize the path, acquire
    /// the stopped-instance mutation lease, and recheck the revision at commit.
    #[cfg(test)]
    pub fn prepare_nbt_edit(&self, edit: &Edit, cancel: &AtomicBool, started: Instant) -> Result<Vec<u8>> {
        Ok(self.prepare_nbt_edit_inner(edit, None, cancel, started)?.bytes)
    }

    pub(crate) fn prepare_nbt_edit_target(
        &self,
        edit: &Edit,
        world: bool,
        cancel: &AtomicBool,
        started: Instant,
    ) -> Result<PreparedNbtEdit> {
        self.prepare_nbt_edit_inner(edit, Some(world), cancel, started)
    }

    fn prepare_nbt_edit_inner(
        &self,
        edit: &Edit,
        world_auth: Option<bool>,
        cancel: &AtomicBool,
        started: Instant,
    ) -> Result<PreparedNbtEdit> {
        super::super::valid(&edit.path)?;
        check(cancel, started)?;
        if let Some(world) = world_auth {
            self.authorize_editor(&edit.path, world)?;
        }
        if edit.expected_revision.is_empty() || edit.snapshot.is_empty() { return Err(Error(428, "需要版本和快照")); }
        if edit.expected_revision.len() > 128 || edit.snapshot.len() > 128 || edit.tag.as_ref().is_some_and(|t| t.len() > 16) {
            return Err(Error(400, "编辑参数无效"));
        }
        if [&edit.name, &edit.value].into_iter().flatten().any(|v| v.len() > u16::MAX as usize) { return Err(Error(413, "编辑值过大")); }
        let query = Query { path: edit.path.clone(), snapshot: Some(edit.snapshot.clone()), ..Default::default() };
        let snapshot = cached(self, &query)?;
        snapshot.verify(self, &edit.expected_revision)?;
        if edit.op.as_deref() == Some("delete_chunk") {
            let slot = edit.chunk.ok_or(Error(400, "需要指定区块槽位"))?;
            if !is_region(&edit.path)
                || edit.index.is_some()
                || edit.tag.is_some()
                || edit.value.is_some()
                || edit.name.is_some()
                || edit.at.is_some()
                || edit.source_node.is_some()
                || edit.source_index.is_some()
            {
                return Err(Error(400, "编辑参数无效"));
            }
            let Data::Region(_) = &snapshot.data else {
                return Err(Error(400, "只能在区域索引中删除区块槽位"));
            };
            if snapshot.size > REGION_EDIT_LIMIT {
                return Err(Error(413, "区域文件超过 64 MiB 编辑限制"));
            }
            let mut file = self.check(&edit.path, &edit.expected_revision, false)?;
            let (mut full, _) = read_stable_limit(&mut file, REGION_EDIT_LIMIT, "区域文件超过编辑大小限制")?;
            let remove_external = region::Region::delete_slot(
                &mut full,
                &edit.path,
                slot,
                REGION_EDIT_LIMIT,
                cancel,
                started,
            )?;
            snapshot.verify(self, &edit.expected_revision)?;
            check(cancel, started)?;
            return Ok(PreparedNbtEdit {
                target_path: edit.path.clone(),
                target_revision: edit.expected_revision.clone(),
                bytes: full,
                remove_external,
            });
        }
        if edit.chunk.is_some() {
            return Err(Error(400, "编辑参数无效"));
        }
        let Data::Nbt(doc) = &snapshot.data else { return Err(Error(400, "请先选择区块节点")); };
        let codec = match snapshot.metadata["compression"].as_str() {
            Some("GZip") => 1, Some("zlib") => 2, Some("none") => 3,
            _ => return Err(Error(415, "不支持该压缩格式")),
        };
        let is_external = is_region(&edit.path) && snapshot.metadata["chunk"]["external"] == true;
        let external = if is_external {
            let (ext_path, ext_rev) = external_source(&snapshot)?;
            if let Some(world) = world_auth {
                self.authorize_editor(&ext_path, world)?;
            }
            Some((ext_path, ext_rev))
        } else {
            if is_region(&edit.path) && snapshot.size > REGION_EDIT_LIMIT {
                return Err(Error(413, "区域文件超过 64 MiB 编辑限制"));
            }
            None
        };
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
        let (target_path, target_revision, out) = if let Some((ext_path, ext_rev)) = external {
            (ext_path, ext_rev, encoded)
        } else if is_region(&edit.path) {
            let slot = snapshot.metadata["chunk"]["slot"].as_u64().ok_or(Error(400, "需要区块快照"))? as usize;
            let mut file = self.check(&edit.path, &edit.expected_revision, false)?;
            let (mut full, _) = read_stable_limit(&mut file, REGION_EDIT_LIMIT, "区域文件超过编辑大小限制")?;
            region::Region::replace_inline(&mut full, slot, codec, &encoded, REGION_EDIT_LIMIT, cancel, started)?;
            (edit.path.clone(), edit.expected_revision.clone(), full)
        } else {
            (edit.path.clone(), edit.expected_revision.clone(), encoded)
        };
        snapshot.verify(self, &edit.expected_revision)?;
        check(cancel, started)?;
        Ok(PreparedNbtEdit {
            target_path,
            target_revision,
            bytes: out,
            remove_external: None,
        })
    }
}
fn compress(w: &mut impl Write, bytes: &[u8], cancel: &AtomicBool, started: Instant) -> Result<()> {
    for chunk in bytes.chunks(65536) { check(cancel, started)?; w.write_all(chunk)?; }
    Ok(())
}
