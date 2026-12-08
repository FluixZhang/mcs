//! Read a single Anvil location table, never chunk payloads. No filesystem writes.
use crate::instance_files::{Error, Result, Root};
use serde_json::{json, Value};
use std::io::Read;

const SLOTS: usize = 32 * 32;
pub const MAX_REGION_INDEX: usize = 65_536;
pub const MAX_BATCH_REGIONS: usize = 64;
const WORLD_REGION_LIMIT: u32 = 58_594;
type Bits = [u8; SLOTS / 8];
fn set(bits: &mut Bits, i: usize) { bits[i >> 3] |= 1 << (i & 7); }

fn hex_bits(bits: &Bits) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    bits.iter()
        .flat_map(|b| [HEX[(b >> 4) as usize] as char, HEX[(b & 15) as usize] as char])
        .collect()
}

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
    json!({"present": hex_bits(present), "invalid": hex_bits(invalid)})
}

fn parse_region_filename(name: &str) -> Option<(i32, i32)> {
    let body = name.strip_prefix("r.")?.strip_suffix(".mca")?;
    let (xs, zs) = body.split_once('.')?;
    let rx: i32 = xs.parse().ok()?;
    let rz: i32 = zs.parse().ok()?;
    if rx.unsigned_abs() > WORLD_REGION_LIMIT || rz.unsigned_abs() > WORLD_REGION_LIMIT {
        return None;
    }
    if format!("r.{rx}.{rz}.mca") != name {
        return None;
    }
    Some((rx, rz))
}

fn region_bits(root: &Root, region_dir: &str, rx: i32, rz: i32) -> Result<(Bits, Bits)> {
    // Slightly beyond vanilla's +/-30M block limit.
    if rx.unsigned_abs() > 60_000 || rz.unsigned_abs() > 60_000 {
        return Err(Error(400, "区域坐标越界"));
    }
    let path = format!("{region_dir}/r.{rx}.{rz}.mca");
    let mut f = match root.open(&path) {
        Ok(f) => f,
        Err(Error(404, _)) => return Ok(([0; 128], [0; 128])),
        Err(e) => return Err(e),
    };
    // Capture the revision before inspecting length: a concurrent truncation
    // must not pass validation using an older length and a newer revision.
    let rev = root.revision(&path, &mut f, false)?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() < 8192 {
        return Err(Error(415, "无效的区域文件头"));
    }
    let mut table = [0; 4096];
    f.read_exact(&mut table)
        .map_err(|_| Error(409, "读取期间区域文件发生变化"))?;
    root.check(&path, &rev, false).map_err(|e| match e {
        Error(404, _) => Error(409, "读取期间区域文件发生变化"),
        other => other,
    })?;
    Ok(locations(&table, meta.len()))
}

/// `region_dir` must be obtained from the validated dimension catalog, not a user path.
pub fn region(root: &Root, region_dir: &str, rx: i32, rz: i32) -> Result<Value> {
    let (present, invalid) = region_bits(root, region_dir, rx, rz)?;
    Ok(data(&present, &invalid))
}

/// List canonical `r.<rx>.<rz>.mca` region coordinates under `region_dir`.
/// `region_dir` must be obtained from the validated dimension catalog.
pub fn list_regions(root: &Root, region_dir: &str) -> Result<Value> {
    let (names, truncated) = match root.names(region_dir, MAX_REGION_INDEX) {
        Ok(res) => res,
        Err(Error(404, _)) => return Ok(json!({ "regions": [], "truncated": false })),
        Err(Error(400, "不是目录")) => return Err(Error(415, "区域路径不是目录")),
        Err(e) => return Err(e),
    };
    let mut coords: Vec<(i32, i32)> = names
        .iter()
        .filter_map(|name| parse_region_filename(name))
        .collect();
    coords.sort_unstable_by_key(|&(rx, rz)| (rz, rx));
    coords.dedup();
    let regions: Vec<[i32; 2]> = coords.into_iter().map(|(rx, rz)| [rx, rz]).collect();
    Ok(json!({ "regions": regions, "truncated": truncated }))
}

/// Read occupancy bitmaps for up to `MAX_BATCH_REGIONS` regions in one request.
/// Individual corrupted/unreadable region files are reported as `"status": "error"`
/// without failing valid siblings in the same batch.
pub fn batch(root: &Root, region_dir: &str, coords: &[(i32, i32)]) -> Result<Value> {
    if coords.is_empty() || coords.len() > MAX_BATCH_REGIONS {
        return Err(Error(400, "批量查询区域数量无效"));
    }
    let dir_exists = match root.open(region_dir) {
        Ok(f) => {
            if !f.metadata()?.is_dir() {
                return Err(Error(415, "区域路径不是目录"));
            }
            true
        }
        Err(Error(404, _)) => false,
        Err(e) => return Err(e),
    };
    let mut items = Vec::with_capacity(coords.len());
    for &(rx, rz) in coords {
        if !dir_exists {
            items.push(json!({
                "rx": rx,
                "rz": rz,
                "status": "ok",
                "present": hex_bits(&[0; 128]),
                "invalid": hex_bits(&[0; 128]),
            }));
            continue;
        }
        match region_bits(root, region_dir, rx, rz) {
            Ok((present, invalid)) => items.push(json!({
                "rx": rx,
                "rz": rz,
                "status": "ok",
                "present": hex_bits(&present),
                "invalid": hex_bits(&invalid),
            })),
            Err(_) => items.push(json!({
                "rx": rx,
                "rz": rz,
                "status": "error",
            })),
        }
    }
    Ok(json!({ "items": items }))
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
    #[test] fn list_regions_filters_canonical_and_handles_missing_dir() {
        let t = tempfile::tempdir().unwrap();
        let root = Root::new(File::open(t.path()).unwrap()).unwrap();
        assert_eq!(
            list_regions(&root, "missing").unwrap(),
            json!({ "regions": [], "truncated": false })
        );
        let dir = t.path().join("region");
        fs::create_dir(&dir).unwrap();
        for name in [
            "r.0.0.mca",
            "r.-2.3.mca",
            "r.1.-1.mca",
            "r.01.0.mca",
            "r.0.-0.mca",
            "r.0.0.mca.bak",
            "c.0.0.mcc",
            "r.99999.0.mca",
            "notes.txt",
        ] {
            fs::write(dir.join(name), [0; 8192]).unwrap();
        }
        assert_eq!(
            list_regions(&root, "region").unwrap(),
            json!({ "regions": [[1, -1], [0, 0], [-2, 3]], "truncated": false })
        );
    }
    #[test] fn batch_isolates_corrupt_regions() {
        let t = tempfile::tempdir().unwrap();
        let root = Root::new(File::open(t.path()).unwrap()).unwrap();
        let dir = t.path().join("region");
        fs::create_dir(&dir).unwrap();
        let mut good = vec![0; 3 * 4096];
        good[..4].copy_from_slice(&[0, 0, 2, 1]);
        fs::write(dir.join("r.0.0.mca"), good).unwrap();
        fs::write(dir.join("r.1.0.mca"), [0; 100]).unwrap();
        let res = batch(&root, "region", &[(0, 0), (1, 0), (2, 0)]).unwrap();
        let items = res["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["status"], "ok");
        assert!(items[0]["present"].as_str().unwrap().starts_with("01"));
        assert_eq!(items[1]["status"], "error");
        assert_eq!(items[2]["status"], "ok");
        assert_eq!(items[2]["present"].as_str().unwrap(), "00".repeat(128));
    }
}
