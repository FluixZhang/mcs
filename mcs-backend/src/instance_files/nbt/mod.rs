//! Immutable preview snapshots and typed, bounded copy-on-write replacements.
//! Metadata checks are not filesystem CAS: the API owns lifecycle/commit locking.
mod edit;
pub use edit::Edit;
mod parser;
mod region;
#[cfg(test)]
mod tests;
use super::{read_stable_limit, Error, Result, Root};
use parser::{check, Document};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::VecDeque, io::Read, os::unix::fs::MetadataExt,
    sync::{atomic::{AtomicBool, AtomicU64, Ordering}, Arc, LazyLock, Mutex}, time::{Duration, Instant}};

pub const INPUT_LIMIT: u64 = 16 * 1024 * 1024;
const OUTPUT_LIMIT: usize = 32 * 1024 * 1024;
const CACHE_LIMIT: usize = 128 * 1024 * 1024;
const RESPONSE_LIMIT: usize = 256 * 1024;
#[derive(Deserialize, Default)]
pub struct Query {
    pub path: String,
    #[serde(default)] pub expected_revision: String,
    pub snapshot: Option<String>,
    pub chunk: Option<usize>,
    #[serde(default)] pub node: usize,
    #[serde(default)] pub offset: usize,
    #[serde(default = "page_limit")] pub limit: usize,
}
fn page_limit() -> usize { 100 }
enum Data { Nbt(Document), Region(region::Region) }
struct Snapshot {
    id: String, scope: String, path: String, revision: String,
    sources: Vec<(String, String)>, size: u64, mtime: i64,
    metadata: Value, data: Data, weight: usize,
}
struct Cached { snapshot: Arc<Snapshot>, touched: Instant }
static CACHE: LazyLock<Mutex<VecDeque<Cached>>> = LazyLock::new(|| Mutex::new(VecDeque::new()));
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
fn expired(cache: &mut VecDeque<Cached>) {
    cache.retain(|e| e.touched.elapsed() < Duration::from_secs(300));
}
fn cached(root: &Root, q: &Query) -> Result<Arc<Snapshot>> {
    let mut cache = CACHE.lock().map_err(|_| Error(503,"NBT 缓存不可用"))?;
    expired(&mut cache);
    let i = cache.iter().position(|e| Some(&e.snapshot.id) == q.snapshot.as_ref()
        && e.snapshot.scope == root.scope && e.snapshot.path == q.path)
        .ok_or(Error(410,"NBT 快照已过期，请重新读取"))?;
    let mut e = cache.remove(i).ok_or(Error(410,"NBT 快照已过期"))?;
    e.touched = Instant::now();
    let result = Arc::clone(&e.snapshot);
    cache.push_back(e);
    Ok(result)
}
fn admit(mut snapshot: Snapshot) -> Result<Arc<Snapshot>> {
    snapshot.weight = std::mem::size_of::<Snapshot>() + snapshot.path.capacity() + snapshot.scope.capacity()
        + snapshot.revision.capacity() + snapshot.id.capacity() + snapshot.metadata.to_string().len()
        + snapshot.sources.capacity() * std::mem::size_of::<(String,String)>()
        + snapshot.sources.iter().map(|(p,r)|p.capacity()+r.capacity()).sum::<usize>()
        + match &snapshot.data { Data::Nbt(d) => d.memory_bytes(), Data::Region(r) => r.memory_bytes() };
    if snapshot.weight > CACHE_LIMIT { return Err(Error(413,"NBT 快照超过内存预算")); }
    let s = Arc::new(snapshot);
    let mut cache = CACHE.lock().map_err(|_| Error(503,"NBT 缓存不可用"))?;
    expired(&mut cache);
    while cache.len() >= 8 || cache.iter().map(|e|e.snapshot.weight).sum::<usize>() + s.weight > CACHE_LIMIT {
        cache.pop_front();
    }
    cache.push_back(Cached { snapshot: Arc::clone(&s), touched: Instant::now() });
    Ok(s)
}
impl Snapshot {
    fn verify(&self, root: &Root, expected: &str) -> Result<()> {
        if expected != self.revision { return Err(Error(409,"文件版本已变化，请重新读取")); }
        for (path, revision) in &self.sources {
            root.check(path, revision, false).map_err(|_| Error(409,"NBT 源文件已变化或不可访问，请重新读取"))?;
        }
        Ok(())
    }
    fn response(&self, q: &Query, cancel: &AtomicBool, started: Instant) -> Result<Value> {
        check(cancel, started)?;
        let mut value = json!({"snapshot":self.id,"revision":self.revision,"size":self.size,
            "mtime":self.mtime,"metadata":self.metadata});
        match &self.data {
            Data::Nbt(d) => {
                value["kind"] = json!("nbt");
                value["page"] = d.page(q.node,q.offset,q.limit,cancel,started)?;
            }
            Data::Region(r) => {
                if q.node != 0 || q.offset != 0 { return Err(Error(400,"区域索引不支持 NBT 节点分页")); }
                value["kind"] = json!("region"); value["chunks"] = r.views();
            }
        }
        if serde_json::to_vec(&value).map_err(|_| Error(500,"NBT 响应失败"))?.len() > RESPONSE_LIMIT {
            return Err(Error(413,"NBT 页面超过响应预算"));
        }
        check(cancel, started)?;
        Ok(value)
    }
}
impl Root {
    pub fn nbt(&self, q: &Query, cancel: &AtomicBool, started: Instant) -> Result<Value> {
        super::valid(&q.path)?;
        check(cancel, started)?;
        if q.expected_revision.is_empty() { return Err(Error(428,"需要文件元信息 revision")); }
        if q.expected_revision.len() > 128 || q.snapshot.as_ref().is_some_and(|s|s.len()>128)
            || q.limit == 0 || q.limit > 100 { return Err(Error(400,"NBT 请求参数无效")); }
        if q.chunk.is_some() && (q.node != 0 || q.offset != 0) { return Err(Error(400,"区块首读不能指定节点分页")); }
        let s = if q.snapshot.is_some() {
            let s = cached(self,q)?;
            s.verify(self,&q.expected_revision)?;
            if let Some(slot) = q.chunk {
                let Data::Region(r) = &s.data else { return Err(Error(400,"只能从区域索引选择区块")); };
                let (bytes, codec, extra, chunk) = r.payload(self,&q.path,&s.revision,slot,cancel,started)?;
                let (bytes, compression) = decode(bytes,Some(codec),cancel,started)?;
                let length = bytes.len();
                let doc = Document::parse(bytes,cancel,started)?;
                let metadata = json!({"format":"Java NBT (big-endian)","compression":compression,
                    "decoded_bytes":length,"data_version":doc.data_version(),"chunk":chunk});
                let mut sources = s.sources.clone(); sources.extend(extra);
                let next = Snapshot { id: next_id(), scope:self.scope.clone(),path:q.path.clone(),
                    revision:s.revision.clone(),sources,size:s.size,mtime:s.mtime,metadata,data:Data::Nbt(doc),weight:0 };
                next.verify(self,&q.expected_revision)?;
                check(cancel,started)?;
                admit(next)?
            } else { s }
        } else {
            if q.chunk.is_some() || q.node != 0 || q.offset != 0 { return Err(Error(400,"先读取 NBT 根或区域索引")); }
            let mut f = self.check(&q.path,&q.expected_revision,false)?;
            let m = f.metadata()?;
            if !m.is_file() { return Err(Error(415,"NBT 预览只支持普通文件")); }
            let (data,metadata) = if is_region(&q.path) {
                let r = region::Region::read(&mut f,m.len(),cancel,started)?;
                (Data::Region(r),json!({"format":"Anvil/Region"}))
            } else {
                let (bytes,_) = read_stable_limit(&mut f,INPUT_LIMIT,"NBT 输入超过 16 MiB，请下载后使用专用工具")?;
                let (bytes,compression) = decode(bytes,None,cancel,started)?;
                let length = bytes.len();
                let doc = Document::parse(bytes,cancel,started)?;
                let metadata = json!({"format":"Java NBT (big-endian)","compression":compression,
                    "decoded_bytes":length,"data_version":doc.data_version()});
                (Data::Nbt(doc),metadata)
            };
            let next = Snapshot { id:next_id(),scope:self.scope.clone(),path:q.path.clone(),revision:q.expected_revision.clone(),
                sources:vec![(q.path.clone(),q.expected_revision.clone())],size:m.len(),mtime:m.mtime(),metadata,data,weight:0 };
            next.verify(self,&q.expected_revision)?;
            check(cancel,started)?;
            admit(next)?
        };
        let response = s.response(q,cancel,started)?;
        s.verify(self,&q.expected_revision)?;
        check(cancel,started)?;
        Ok(response)
    }
}
fn next_id() -> String { format!("nbt-{:x}",NEXT_ID.fetch_add(1,Ordering::Relaxed)) }
pub fn external_chunk_path(path: &str, chunk: &Value) -> Option<String> {
    region::external_chunk_path(path, chunk)
}
pub(super) fn is_region(path: &str) -> bool {
    path.rsplit('.').next().is_some_and(|ext|ext.eq_ignore_ascii_case("mca")||ext.eq_ignore_ascii_case("mcr"))
}
fn bounded(reader: &mut impl Read, cancel: &AtomicBool, started: Instant) -> Result<Vec<u8>> {
    let mut result=Vec::new(); let mut buf=[0u8;8192];
    loop {
        check(cancel,started)?;
        let n=reader.read(&mut buf).map_err(|_| Error(415,"NBT 压缩数据损坏或不完整"))?;
        if n==0 { break; }
        if result.len()+n>OUTPUT_LIMIT { return Err(Error(413,"NBT 解压结果超过 32 MiB")); }
        result.extend_from_slice(&buf[..n]);
    }
    check(cancel,started)?;
    Ok(result)
}
fn decode(bytes: Vec<u8>, codec: Option<u8>, cancel: &AtomicBool, started: Instant) -> Result<(Vec<u8>, &'static str)> {
    check(cancel,started)?;
    if bytes.len() as u64 > INPUT_LIMIT { return Err(Error(413,"NBT 压缩输入超过 16 MiB")); }
    let codec = codec.unwrap_or_else(|| {
        if bytes.starts_with(&[31,139]) { 1 }
        else if bytes.len()>=2 && bytes[0]&15==8 && bytes[0]>>4<=7 && u16::from_be_bytes([bytes[0],bytes[1]])%31==0 { 2 }
        else if bytes.first()==Some(&10) { 3 } else { 0 }
    });
    let (result,name)=match codec {
        1 => {
            let mut decoder=flate2::bufread::GzDecoder::new(bytes.as_slice());
            let out=bounded(&mut decoder,cancel,started)?;
            if !decoder.into_inner().is_empty() { return Err(Error(415,"NBT GZip 含尾随数据或多个成员")); }
            (out,"GZip")
        }
        2 => {
            let mut decoder=flate2::bufread::ZlibDecoder::new(bytes.as_slice());
            let out=bounded(&mut decoder,cancel,started)?;
            if !decoder.into_inner().is_empty() { return Err(Error(415,"NBT zlib 含尾随数据")); }
            (out,"zlib")
        }
        3 => (bytes,"none"),
        4 => return Err(Error(415,"暂不支持 LZ4 区块压缩，请下载后使用专用工具")),
        _ => return Err(Error(415,"未识别 Java NBT 或不支持该压缩方式")),
    };
    check(cancel,started)?;
    Ok((result,name))
}
