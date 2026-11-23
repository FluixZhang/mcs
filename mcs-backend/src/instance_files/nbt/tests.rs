use super::*;
mod edit;
use std::{fs::{self, File}, io::{Seek, SeekFrom, Write}, os::unix::fs::symlink};
static TEST_LOCK: Mutex<()> = Mutex::new(());
fn q(root: &Root,path: &str) -> Query {
    let mut f=root.open(path).unwrap();
    Query { path:path.into(),expected_revision:root.revision(path,&mut f,false).unwrap(),limit:100,..Default::default() }
}
fn run(root: &Root,q: &Query) -> Result<Value> { root.nbt(q,&AtomicBool::new(false),Instant::now()) }
fn fixture() -> Vec<u8> { vec![10,0,0,3,0,1,b'x',0,0,0,42,0] }
fn encoded(bytes: &[u8],gzip: bool) -> Vec<u8> {
    if gzip { let mut w=flate2::write::GzEncoder::new(Vec::new(),flate2::Compression::fast()); w.write_all(bytes).unwrap(); w.finish().unwrap() }
    else { let mut w=flate2::write::ZlibEncoder::new(Vec::new(),flate2::Compression::fast()); w.write_all(bytes).unwrap(); w.finish().unwrap() }
}
#[test]
fn compression_limits_corruption_and_tail() {
    let flag=AtomicBool::new(false);
    for gzip in [true,false] {
        let bytes=encoded(&fixture(),gzip);
        assert_eq!(decode(bytes.clone(),None,&flag,Instant::now()).unwrap().0,fixture());
        let mut tail=bytes.clone(); tail.push(0);
        assert_eq!(decode(tail,None,&flag,Instant::now()).unwrap_err().0,415);
        for missing in [1,4,8] {
            let mut truncated=bytes.clone(); truncated.truncate(truncated.len()-missing);
            assert!(decode(truncated,None,&flag,Instant::now()).is_err(),"truncated gzip={gzip}, missing={missing}");
        }
        let bomb=encoded(&vec![0;OUTPUT_LIMIT+1],gzip);
        assert_eq!(decode(bomb,None,&flag,Instant::now()).unwrap_err().0,413);
    }
    assert_eq!(decode(vec![10;INPUT_LIMIT as usize+1],None,&flag,Instant::now()).unwrap_err().0,413);
    assert_eq!(decode(fixture(),Some(4),&flag,Instant::now()).unwrap_err().0,415);
    assert_eq!(decode(vec![b'P',b'K'],None,&flag,Instant::now()).unwrap_err().0,415);
}
#[test]
fn snapshot_pages_are_bound_to_root_path_and_revision() {
    let _guard=TEST_LOCK.lock().unwrap();
    let dir=tempfile::tempdir().unwrap(); fs::write(dir.path().join("x.dat"),fixture()).unwrap();
    let root=Root::new(File::open(dir.path()).unwrap()).unwrap().scoped("a","created");
    let mut query=q(&root,"x.dat"); let first=run(&root,&query).unwrap();
    assert_eq!(first["page"]["children"][0]["value"],"42");
    query.snapshot=Some(first["snapshot"].as_str().unwrap().into()); query.node=1;
    assert_eq!(run(&root,&query).unwrap()["page"]["node"]["value"],"42");
    let other=Root::new(File::open(dir.path()).unwrap()).unwrap().scoped("other","created");
    assert_eq!(run(&other,&query).unwrap_err().0,410);
    query.path="missing.dat".into(); assert_eq!(run(&root,&query).unwrap_err().0,410); query.path="x.dat".into();
    fs::write(dir.path().join("new"),fixture()).unwrap(); fs::rename(dir.path().join("new"),dir.path().join("x.dat")).unwrap();
    assert_eq!(run(&root,&query).unwrap_err().0,409);
    query.snapshot=Some("expired".into()); assert_eq!(run(&root,&query).unwrap_err().0,410);
    query.expected_revision.clear(); assert_eq!(run(&root,&query).unwrap_err().0,428);
}
fn region_file(path: &std::path::Path,external: bool) {
    let mut file=File::create(path).unwrap(); let mut bytes=vec![0u8;12288];
    bytes[..4].copy_from_slice(&513u32.to_be_bytes());
    bytes[4096..4100].copy_from_slice(&123u32.to_be_bytes());
    let payload=encoded(&fixture(),false);
    let length=if external {1} else {1+payload.len() as u32};
    bytes[8192..8196].copy_from_slice(&length.to_be_bytes()); bytes[8196]=if external {130} else {2};
    if !external {bytes[8197..8197+payload.len()].copy_from_slice(&payload);}
    file.write_all(&bytes).unwrap();
}
#[test]
fn large_region_is_indexed_and_chunks_are_lazy() {
    let _guard=TEST_LOCK.lock().unwrap();
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("r.-2.3.mca"); region_file(&path,false);
    File::options().write(true).open(&path).unwrap().set_len(2*1024*1024*1024).unwrap();
    let root=Root::new(File::open(dir.path()).unwrap()).unwrap(); let mut query=q(&root,"r.-2.3.mca");
    let index=run(&root,&query).unwrap(); assert_eq!(index["kind"],"region"); assert_eq!(index["chunks"][0]["valid"],true);
    assert!(index.get("page").is_none()); assert_eq!(index["size"],2u64*1024*1024*1024);
    query.snapshot=Some(index["snapshot"].as_str().unwrap().into()); query.chunk=Some(0);
    let chunk=run(&root,&query).unwrap(); assert_eq!(chunk["page"]["children"][0]["value"],"42");
    assert_eq!(chunk["metadata"]["chunk"]["world_x"],-64); assert_eq!(chunk["metadata"]["chunk"]["world_z"],96);
    query.chunk=Some(1); assert_eq!(run(&root,&query).unwrap_err().0,404);
    query.chunk=Some(1024); assert_eq!(run(&root,&query).unwrap_err().0,400);
}
#[test]
fn external_chunks_have_independent_revisions_and_link_guards() {
    let _guard=TEST_LOCK.lock().unwrap();
    let dir=tempfile::tempdir().unwrap(); region_file(&dir.path().join("r.0.0.mca"),true);
    fs::write(dir.path().join("c.0.0.mcc"),encoded(&fixture(),false)).unwrap();
    let root=Root::new(File::open(dir.path()).unwrap()).unwrap(); let mut query=q(&root,"r.0.0.mca");
    let index=run(&root,&query).unwrap(); query.snapshot=Some(index["snapshot"].as_str().unwrap().into()); query.chunk=Some(0);
    let chunk=run(&root,&query).unwrap(); assert_eq!(chunk["metadata"]["chunk"]["external"],true);
    let mut page_query=q(&root,"r.0.0.mca"); page_query.snapshot=Some(chunk["snapshot"].as_str().unwrap().into());
    fs::write(dir.path().join("c.0.0.mcc"),encoded(&fixture(),true)).unwrap();
    assert_eq!(run(&root,&page_query).unwrap_err().0,409);
    fs::remove_file(dir.path().join("c.0.0.mcc")).unwrap();
    symlink("r.0.0.mca",dir.path().join("c.0.0.mcc")).unwrap();
    assert_eq!(run(&root,&query).unwrap_err().0,403);
}
#[test]
fn invalid_region_offsets_overlaps_and_payload_lengths() {
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("r.0.0.mcr"); region_file(&path,false);
    let mut f=File::options().read(true).write(true).open(&path).unwrap();
    f.seek(SeekFrom::Start(4)).unwrap(); f.write_all(&513u32.to_be_bytes()).unwrap();
    f.write_all(&257u32.to_be_bytes()).unwrap(); f.write_all(&25601u32.to_be_bytes()).unwrap();
    let r=region::Region::read(&mut f,12288,&AtomicBool::new(false),Instant::now()).unwrap();
    for v in r.views().as_array().unwrap() { assert_eq!(v["valid"],false); }
    region_file(&path,false); let mut f=File::options().write(true).open(&path).unwrap();
    f.seek(SeekFrom::Start(8192)).unwrap(); f.write_all(&4096u32.to_be_bytes()).unwrap();
    let root=Root::new(File::open(dir.path()).unwrap()).unwrap(); let mut f=root.open("r.0.0.mcr").unwrap();
    let revision=root.revision("r.0.0.mcr",&mut f,false).unwrap();
    let r=region::Region::read(&mut f,12288,&AtomicBool::new(false),Instant::now()).unwrap();
    assert_eq!(r.payload(&root,"r.0.0.mcr",&revision,0,&AtomicBool::new(false),Instant::now()).unwrap_err().0,415);
}
