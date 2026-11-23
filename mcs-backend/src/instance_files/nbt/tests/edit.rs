use super::*;

fn request(q: &Query, s: &Value, node: usize, value: &str) -> Edit {
    Edit { path: q.path.clone(), expected_revision: q.expected_revision.clone(),
        snapshot: s["snapshot"].as_str().unwrap().into(), node, index: None, tag: None, value: Some(value.into()), ..Default::default() }
}
fn prepare(r: &Root, e: &Edit) -> Result<Vec<u8>> {
    r.prepare_nbt_edit(e, &AtomicBool::new(false), Instant::now())
}

#[test]
fn scalar_and_virtual_edits_preserve_unrelated_bytes_and_compression() {
    let _guard = TEST_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = Root::new(File::open(dir.path()).unwrap()).unwrap();
    let path = dir.path().join("x.dat");
    // Duplicate names are legal. Never resolve by displayed name. The string is
    // followed by a LongArray to test a length-changing edit before other data.
    let bytes = vec![10,0,0, 1,0,1,b'x',255, 8,0,1,b'x',0,1,b'A', 12,0,0,0,0,0,2,
        0,1,2,3,4,5,6,7, 0,1,2,3,4,5,6,7, 0];
    for compression in ["none", "GZip", "zlib"] {
        let source = if compression == "none" { bytes.clone() } else { encoded(&bytes, compression == "GZip") };
        fs::write(&path, &source).unwrap();
        let q = q(&root,"x.dat"); let s = run(&root, &q).unwrap();
        let mut e = request(&q, &s, 2, "\0🎉");
        let output = prepare(&root, &e).unwrap();
        let (raw, format) = decode(output, None, &AtomicBool::new(false), Instant::now()).unwrap();
        assert_eq!(format, compression);
        let mut expect = bytes.clone(); expect.splice(12..15,[0,8,0xc0,0x80,0xed,0xa0,0xbc,0xed,0xbe,0x89]);
        assert_eq!(raw, expect);
        e.node = 3; e.index = Some(1); e.value = Some(i64::MIN.to_string());
        let output = prepare(&root, &e).unwrap();
        let mut expect = bytes.clone(); expect[30..38].copy_from_slice(&i64::MIN.to_be_bytes());
        assert_eq!(decode(output, None, &AtomicBool::new(false), Instant::now()).unwrap().0, expect);
        e.index = Some(2); assert_eq!(prepare(&root,&e).unwrap_err().0,400);
        e.index = None; assert_eq!(prepare(&root,&e).unwrap_err().0,400);
        e.node = 1; assert_eq!(prepare(&root,&e).unwrap_err().0,400); // Byte overflow
        e.value = Some("42".into()); e.tag = Some("Int".into()); assert_eq!(prepare(&root,&e).unwrap_err().0,400);
        e.tag = None; e.node = 0; assert_eq!(prepare(&root,&e).unwrap_err().0,400);
        assert_eq!(fs::read(&path).unwrap(),source);
        fs::write(&path,fixture()).unwrap(); assert_eq!(prepare(&root,&e).unwrap_err().0,409);
    }
}

#[test]
fn region_edit_is_copy_on_write_and_refuses_unsafe_layouts() {
    let _guard = TEST_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap(); let name = "r.0.0.mca"; let path = dir.path().join(name);
    let root = Root::new(File::open(dir.path()).unwrap()).unwrap();
    region_file(&path,false);
    let mut source = fs::read(&path).unwrap(); source.extend_from_within(8192..12288);
    source[4..8].copy_from_slice(&769u32.to_be_bytes());
    let request_for = |bytes: &[u8]| {
        fs::write(&path,bytes).unwrap(); let mut q = q(&root,name);
        let index = run(&root,&q).unwrap(); q.snapshot = Some(index["snapshot"].as_str().unwrap().into()); q.chunk = Some(0);
        request(&q,&run(&root,&q).unwrap(),1,"-1")
    };
    let e = request_for(&source); let replacement = prepare(&root,&e).unwrap();
    assert_eq!(fs::read(&path).unwrap(),source);
    assert_eq!(&replacement[..4096],&source[..4096]); assert_eq!(&replacement[4100..8192],&source[4100..8192]);
    assert_eq!(&replacement[12288..],&source[12288..]);
    let len = u32::from_be_bytes(replacement[8192..8196].try_into().unwrap()) as usize;
    let mut expected = fixture(); expected[7..11].fill(255);
    assert_eq!(decode(replacement[8197..8196+len].to_vec(),Some(2),&AtomicBool::new(false),Instant::now()).unwrap().0,expected);
    // Structural mutation of the same internal chunk: preserve neighboring sectors
    // byte-for-byte and re-open the resulting region using a fresh snapshot.
    let mut insert = e; insert.node = 0; insert.op = Some("insert".into());
    insert.name = Some("q".into()); insert.tag = Some("List".into()); insert.value = None;
    let structural = prepare(&root,&insert).unwrap(); assert_eq!(&structural[12288..], &source[12288..]);
    fs::write(&path,&structural).unwrap(); assert_eq!(prepare(&root,&insert).unwrap_err().0,409);
    let mut query = q(&root,name); let index = run(&root,&query).unwrap();
    query.snapshot = Some(index["snapshot"].as_str().unwrap().into()); query.chunk = Some(0);
    let children = run(&root,&query).unwrap()["page"]["children"].as_array().unwrap().clone();
    assert_eq!(children[1]["name"], "q"); assert_eq!(children[1]["element_tag"], "End");
    source[12288..12292].copy_from_slice(&4096u32.to_be_bytes());
    let e = request_for(&source); assert_eq!(prepare(&root,&e).unwrap_err().0,415);
    assert_eq!(fs::read(&path).unwrap(),source);
    let mut short = vec![0u8;12288]; short[..4].copy_from_slice(&513u32.to_be_bytes());
    let body = [10,0,0,8,0,0,0,1,b'x',0];
    short[8192..8196].copy_from_slice(&(body.len() as u32 + 1).to_be_bytes()); short[8196]=3;
    short[8197..8197+body.len()].copy_from_slice(&body);
    let mut e = request_for(&short); e.value=Some("x".repeat(4096)); assert_eq!(prepare(&root,&e).unwrap_err().0,413);
    assert_eq!(fs::read(&path).unwrap(),short);
}

#[test]
#[ignore = "set NBT_EDIT_AUDIT_REGION to a real inline region containing slot 0"]
fn real_region_edit_audit_on_scratch_copy() {
    let _guard = TEST_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let source = std::env::var("NBT_EDIT_AUDIT_REGION").unwrap();
    let name = "r.0.0.mca";
    // Never open the supplied region for writing. Only modify our own temp copy.
    let copied = dir.path().join(name);
    fs::copy(source, &copied).unwrap();
    let root = Root::new(File::open(dir.path()).unwrap()).unwrap();
    let read_chunk = || {
        let mut q = q(&root, name);
        let index = run(&root, &q).unwrap();
        q.snapshot = Some(index["snapshot"].as_str().unwrap().into());
        q.chunk = Some(0);
        let chunk = run(&root, &q).unwrap();
        (q, chunk)
    };
    let (_, before) = read_chunk();
    let field = |page: &Value| page["page"]["children"].as_array().unwrap().iter()
        .find(|child| child["name"] == "InhabitedTime").unwrap().clone();
    let target = field(&before);
    let new_time = (target["value"].as_str().unwrap().parse::<i64>().unwrap() + 1).to_string();
    let q = q(&root, name);
    let e = request(&q, &before, target["id"].as_u64().unwrap() as usize, &new_time);
    let replacement = prepare(&root, &e).unwrap();
    let old = fs::read(&copied).unwrap();
    let location = u32::from_be_bytes(old[..4].try_into().unwrap());
    let start = ((location >> 8) * 4096) as usize;
    let end = start + ((location & 255) * 4096) as usize;
    assert_eq!(replacement[..4096], old[..4096]);
    assert_eq!(replacement[4100..start], old[4100..start]);
    assert_eq!(replacement[end..], old[end..]);
    fs::write(copied, replacement).unwrap();
    let (_, after) = read_chunk();
    assert_eq!(field(&after)["value"], new_time);
    assert_eq!(before["metadata"]["compression"], after["metadata"]["compression"]);
}
