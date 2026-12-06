use super::{check, read_stable_limit, Error, Result, Root, INPUT_LIMIT};
use serde_json::{json, Value};
use std::{io::{Read, Seek, SeekFrom}, sync::atomic::AtomicBool, time::Instant};
mod edit;

struct Slot { slot: usize, offset: u64, sectors: u64, timestamp: u32, problem: Option<&'static str> }
pub(super) struct Region { slots: Vec<Slot> }
type Payload = (Vec<u8>, u8, Vec<(String,String)>, Value);
impl Region {
    pub fn read(f: &mut (impl Read + Seek), size: u64, cancel: &AtomicBool, started: Instant) -> Result<Self> {
        check(cancel,started)?;
        if size < 8192 { return Err(Error(415,"区域文件缺少完整 8 KiB 索引")); }
        let mut header=[0u8;8192];
        f.seek(SeekFrom::Start(0))?;
        f.read_exact(&mut header).map_err(|_| Error(409,"读取区域索引时文件已变化"))?;
        let aligned_size = size.checked_next_multiple_of(4096).unwrap_or(size);
        let mut slots=Vec::new();
        for slot in 0..1024 {
            let raw=word(&header[slot*4..slot*4+4]);
            if raw==0 { continue; }
            let offset=u64::from(raw>>8); let sectors=u64::from(raw&255);
            let problem=if offset<2 || sectors==0 { Some("区块指向保留索引或没有分配扇区") }
                else if (offset+sectors)*4096>size {
                    // Minecraft's RegionFile may omit trailing zero-padding in the final 4 KiB sector.
                    // Accept it only when the sector span fits the aligned length and the full chunk
                    // record (header + compressed payload) is already present within `size`.
                    let start = offset * 4096;
                    let fits_unpadded = (offset + sectors) * 4096 <= aligned_size
                        && start.checked_add(5).is_some_and(|min_end| min_end <= size)
                        && {
                            let mut head = [0u8; 5];
                            f.seek(SeekFrom::Start(start)).is_ok()
                                && f.read_exact(&mut head).is_ok()
                                && {
                                    let length = u64::from(word(&head[..4]));
                                    length >= 1
                                        && length + 4 <= sectors * 4096
                                        && start.checked_add(4 + length).is_some_and(|end| end <= size)
                                }
                        };
                    if fits_unpadded { None } else { Some("区块扇区超出文件边界") }
                } else { None };
            slots.push(Slot { slot,offset,sectors,timestamp:word(&header[4096+slot*4..4100+slot*4]),problem });
        }
        // Bounded at 1024 slots; mark both participants, including nested overlaps.
        for i in 0..slots.len() {
            check(cancel,started)?;
            for j in i+1..slots.len() {
                if slots[i].offset < slots[j].offset+slots[j].sectors
                    && slots[j].offset < slots[i].offset+slots[i].sectors {
                    slots[i].problem=Some("区块扇区与其他槽位重叠");
                    slots[j].problem=Some("区块扇区与其他槽位重叠");
                }
            }
        }
        Ok(Self { slots })
    }
    pub fn memory_bytes(&self) -> usize { std::mem::size_of::<Self>()+self.slots.capacity()*std::mem::size_of::<Slot>() }
    pub fn views(&self) -> Value {
        Value::Array(self.slots.iter().map(|s|json!({"slot":s.slot,"x":s.slot%32,"z":s.slot/32,
            "timestamp":s.timestamp,"valid":s.problem.is_none(),"problem":s.problem})).collect())
    }
    pub fn payload(&self, root: &Root, path: &str, revision: &str, slot: usize,
        cancel: &AtomicBool, started: Instant) -> Result<Payload> {
        check(cancel,started)?;
        if slot>=1024 { return Err(Error(400,"区块槽位必须为 0–1023")); }
        let s=self.slots.iter().find(|s|s.slot==slot).ok_or(Error(404,"区块槽位未分配"))?;
        if let Some(problem)=s.problem { return Err(Error(415,problem)); }
        let mut file=root.check(path,revision,false)?;
        file.seek(SeekFrom::Start(s.offset*4096))?;
        let mut head=[0u8;5];
        file.read_exact(&mut head).map_err(|_| Error(409,"读取区块头时文件已变化"))?;
        let length=u64::from(word(&head[..4]));
        if length<1 || length+4>s.sectors*4096 { return Err(Error(415,"区块负载长度超出分配扇区")); }
        let codec=head[4]&127; let external=head[4]&128!=0;
        if !(1..=3).contains(&codec) {
            return Err(Error(415,if codec==4 { "暂不支持 LZ4 区块压缩，请下载后使用专用工具" }
                else { "不支持该区块压缩方式" }));
        }
        let coords=region_coordinates(path);
        let mut meta=json!({"slot":slot,"x":slot%32,"z":slot/32,"timestamp":s.timestamp,"external":external});
        let world=coords.map(|(x,z)|(x*32+(slot%32) as i64,z*32+(slot/32) as i64));
        if let Some((x,z))=world { meta["world_x"]=json!(x); meta["world_z"]=json!(z); }
        let mut sources=vec![];
        let bytes=if external {
            if length!=1 { return Err(Error(415,"外置区块索引长度无效")); }
            let (x,z)=world.ok_or(Error(415,"外置区块需要标准 r.x.z.mca/mcr 文件名"))?;
            let parent=path.rsplit_once('/').map(|p|format!("{}/",p.0)).unwrap_or_default();
            let external_path=format!("{parent}c.{x}.{z}.mcc");
            let mut external_file=root.open_view(&external_path)?;
            let revision=root.revision(&external_path,&mut external_file,false)?;
            let (bytes,_)=read_stable_limit(&mut external_file,INPUT_LIMIT,"外置区块压缩输入超过 16 MiB")?;
            sources.push((external_path,revision));
            bytes
        } else {
            let mut bytes=vec![0u8;(length-1) as usize];
            file.read_exact(&mut bytes).map_err(|_| Error(409,"读取区块时文件已变化"))?;
            bytes
        };
        check(cancel,started)?;
        Ok((bytes,codec,sources,meta))
    }
}
pub(super) fn external_chunk_path(path: &str, chunk: &Value) -> Option<String> {
    if chunk["external"] != true {
        return None;
    }
    let x = chunk["world_x"].as_i64()?;
    let z = chunk["world_z"].as_i64()?;
    let parent = path.rsplit_once('/').map(|p| format!("{}/", p.0)).unwrap_or_default();
    Some(format!("{parent}c.{x}.{z}.mcc"))
}
fn word(b: &[u8]) -> u32 { u32::from_be_bytes([b[0],b[1],b[2],b[3]]) }
fn region_coordinates(path: &str) -> Option<(i64,i64)> {
    let name=path.rsplit('/').next()?;
    let mut p=name.split('.');
    if p.next()? != "r" { return None; }
    let x=p.next()?.parse::<i32>().ok()?; let z=p.next()?.parse::<i32>().ok()?;
    let ext=p.next()?;
    if p.next().is_some() || !(ext.eq_ignore_ascii_case("mca")||ext.eq_ignore_ascii_case("mcr")) { return None; }
    Some((i64::from(x),i64::from(z)))
}
