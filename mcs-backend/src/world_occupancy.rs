//! Read a single Anvil location table, never chunk payloads. No filesystem writes.
use crate::instance_files::{Error, Result, Root};
use serde_json::{json, Value};
use std::io::Read;

const SLOTS: usize = 32 * 32;
type Bits = [u8; SLOTS / 8];
fn set(bits: &mut Bits, i: usize) { bits[i >> 3] |= 1 << (i & 7); }

fn locations(header: &[u8; 4096], file_len: u64) -> (Bits, Bits) {
    let (mut present, mut invalid) = ([0; 128], [0; 128]);
    let aligned_len = file_len.checked_next_multiple_of(4096).unwrap_or(file_len);
    let mut spans = Vec::with_capacity(SLOTS);
    for (i, ptr) in header.chunks_exact(4).enumerate() {
        let p = u32::from_be_bytes(ptr.try_into().unwrap());
        if p == 0 { continue; }
        let start = p >> 8;
        let n = p & 255;
        let end = start + n;
        if start < 2 || n == 0 || u64::from(end) * 4096 > aligned_len {
            set(&mut invalid, i);
        }
        if n > 0 { spans.push((start, end, i)); }
    }
    // In sorted order a span with a prior overlap always intersects the prior
    // furthest-reaching span. All other overlapping prior spans are already marked.
    spans.sort_unstable();
    let (mut far, mut owner) = (0, 0);
    for (start, end, slot) in spans {
        if start < far { set(&mut invalid, slot); set(&mut invalid, owner); }
        if end > far { far = end; owner = slot; }
        set(&mut present, slot);
    }
    for (p,bad) in present.iter_mut().zip(invalid) { *p &= !bad; }
    (present, invalid)
}
fn data(present: &Bits, invalid: &Bits) -> Value {
    let hex = |bits:&Bits| -> String { const HEX:&[u8;16]=b"0123456789abcdef"; bits.iter().flat_map(|b| [HEX[(b>>4) as usize] as char, HEX[(b&15) as usize] as char]).collect() };
    json!({"present":hex(present), "invalid":hex(invalid)})
}
/// `region_dir` must be obtained from the validated dimension catalog, not a user path.
pub fn region(root: &Root, region_dir: &str, rx: i32, rz: i32) -> Result<Value> {
    // Slightly beyond vanilla's +/-30M block limit.
    if rx.unsigned_abs() > 60_000 || rz.unsigned_abs() > 60_000 { return Err(Error(400,"区域坐标越界")); }
    let path = format!("{region_dir}/r.{rx}.{rz}.mca");
    let mut f = match root.open(&path) { Ok(f) => f, Err(Error(404,_)) => return Ok(data(&[0;128], &[0;128])), Err(e) => return Err(e) };
    // Capture the revision before inspecting length: a concurrent truncation
    // must not pass validation using an older length and a newer revision.
    let rev = root.revision(&path,&mut f,false)?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() < 8192 { return Err(Error(415,"无效的区域文件头")); }
    let mut table = [0;4096];
    f.read_exact(&mut table).map_err(|_|Error(409,"读取期间区域文件发生变化"))?;
    root.check(&path,&rev,false).map_err(|e| match e {
        Error(404, _) => Error(409, "读取期间区域文件发生变化"),
        other => other,
    })?;
    let (present,invalid) = locations(&table,meta.len());
    Ok(data(&present,&invalid))
}
#[cfg(test)] mod tests {
    use super::*;
    use std::fs::{self, File};
    #[test] fn sparse_nested_and_outside_spans(){
        let mut header=[0;4096];
        for (slot,pointer) in [(0,0x201u32),(7,0x309),(8,0x401),(9,0x501),(10,0x100),(11,0x20001),(1023,0xc01)] {
            header[slot*4..slot*4+4].copy_from_slice(&pointer.to_be_bytes());
        }
        let (ok,bad)=locations(&header,13*4096);
        assert_eq!((ok[0],bad[0]),(1,128));assert_eq!((ok[1],bad[1]),(0,15));assert_eq!(ok[127],128);
    }
    #[test] fn scoped_absent_short_and_link(){
        use std::os::unix::fs::symlink;
        let t=tempfile::tempdir().unwrap();let root=Root::new(File::open(t.path()).unwrap()).unwrap();
        fs::create_dir(t.path().join("region")).unwrap();
        assert_eq!(region(&root,"region",0,0).unwrap()["present"].as_str().unwrap().len(),256);
        fs::write(t.path().join("region/r.-1.0.mca"),[0;512]).unwrap();
        assert_eq!(region(&root,"region",-1,0).unwrap_err().0,415);
        symlink("r.-1.0.mca",t.path().join("region/r.1.0.mca")).unwrap();
        assert_eq!(region(&root,"region",1,0).unwrap_err().0,403);
        assert_eq!(region(&root,"region",i32::MIN,0).unwrap_err().0,400);
    }
}
