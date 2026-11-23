use super::*;
mod structural;
fn text(b: &[u8]) -> Vec<u8> { let mut v = (b.len() as u16).to_be_bytes().to_vec(); v.extend(b); v }
fn tag(k: u8, name: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut v = vec![k]; v.extend(text(name)); v.extend(payload); v
}
fn root(tags: Vec<Vec<u8>>) -> Vec<u8> {
    let mut v = vec![10,0,0]; for t in tags { v.extend(t); } v.push(0); v
}
fn parse(b: Vec<u8>) -> Document { Document::parse(b, &AtomicBool::new(false), Instant::now()).unwrap() }
fn rejects(b: Vec<u8>) { assert!(Document::parse(b, &AtomicBool::new(false), Instant::now()).is_err()); }
fn page(d: &Document, id: usize, off: usize, limit: usize) -> Result<Value> {
    d.page(id, off, limit, &AtomicBool::new(false), Instant::now())
}
fn array(n: i32, bytes: &[u8]) -> Vec<u8> { let mut v = n.to_be_bytes().to_vec(); v.extend(bytes); v }
#[test]
fn all_tags_and_precision() {
    let mut list = vec![2]; list.extend(array(2, &[255,254,0,3]));
    let d = parse(root(vec![
        tag(1,b"b",&[255]), tag(2,b"s",&(-1234i16).to_be_bytes()),
        tag(3,b"i",&i32::MIN.to_be_bytes()), tag(4,b"l",&i64::MAX.to_be_bytes()),
        tag(5,b"f",&0.1f32.to_be_bytes()), tag(6,b"d",&(-2.25f64).to_be_bytes()),
        tag(7,b"ba",&array(2,&[128,127])), tag(8,b"str",&text(b"hello")),
        tag(9,b"list",&list), tag(10,b"compound",&[0]),
        tag(11,b"ia",&array(1,&i32::MIN.to_be_bytes())),
        tag(12,b"la",&array(1,&i64::MIN.to_be_bytes())),
    ]));
    let p = page(&d,0,0,100).unwrap(); let c = p["children"].as_array().unwrap();
    assert_eq!(c.len(),12);
    for (i,v) in ["-1","-1234","-2147483648","9223372036854775807","0.1","-2.25"].iter().enumerate() {
        assert_eq!(c[i]["value"],*v);
    }
    assert_eq!(c[7]["value"],"hello");
    for (i,expected) in [(6,"-128"),(8,"-2"),(10,"-2147483648"),(11,"-9223372036854775808")] {
        let p = page(&d,c[i]["id"].as_u64().unwrap() as usize,0,100).unwrap();
        assert_eq!(p["children"][0]["value"],expected);
    }
}
#[test]
fn invalid_lengths_roots_lists_and_tail() {
    for k in [7,11,12] { for n in [-1,i32::MAX] { rejects(root(vec![tag(k,b"x",&n.to_be_bytes())])); } }
    for bytes in [vec![0],vec![10,0,0],vec![10,0,0,13,0,0,0],vec![10,0,0,0,0]] { rejects(bytes); }
    rejects(tag(1,b"x",&[1]));
    for (k,n) in [(0,1),(13,0),(1,-1)] {
        let mut b=vec![k]; b.extend(array(n,&[])); rejects(root(vec![tag(9,b"x",&b)]));
    }
    for k in 0..=12 { let mut b=vec![k]; b.extend(array(0,&[])); parse(root(vec![tag(9,b"x",&b)])); }
    rejects(root(vec![tag(7,b"x",&[1,0,0,0,42])]));
}
fn nested(n: usize) -> Vec<u8> { let mut b=vec![]; for _ in 0..n { b.extend([10,0,0]); } b.resize(b.len()+n,0); b }
#[test]
fn depth_nodes_and_arrays() {
    parse(nested(64)); rejects(nested(65));
    // Numeric List elements are logical nodes, not index entries.
    let mut b=vec![1]; b.extend(array(150_000,&vec![1;150_000]));
    let d = parse(root(vec![tag(9,b"x",&b)]));
    assert_eq!(d.nodes.len(),2); assert_eq!(d.nodes[1].count(),150_000);
    let d=parse(root(vec![tag(7,b"a",&array(150_000,&vec![1;150_000]))]));
    assert_eq!(d.nodes.len(),2); assert_eq!(d.nodes[1].count(),150_000);
}
#[test]
fn pagination_duplicates_and_long_arrays() {
    let mut b=vec![]; for n in [i64::MIN,9_007_199_254_740_993,i64::MAX] { b.extend(n.to_be_bytes()); }
    let d=parse(root(vec![tag(12,b"same",&array(3,&b)),tag(1,b"same",&[2])]));
    let p=page(&d,1,0,2).unwrap();
    assert!(p["children"][0]["id"].is_null()); assert_eq!(p["children"][1]["value"],"9007199254740993");
    assert_eq!(p["next_offset"],2); let p=page(&d,1,2,2).unwrap();
    assert_eq!(p["children"][0]["name"],"[2]"); assert!(p["next_offset"].is_null());
    assert!(page(&d,1,3,1).unwrap()["children"].as_array().unwrap().is_empty());
    for (id,off,limit) in [(1,4,1),(1,usize::MAX,1),(1,0,0),(1,0,101),(usize::MAX,0,1)] {
        assert!(page(&d,id,off,limit).is_err());
    }
    let p=page(&d,0,0,100).unwrap();
    assert_eq!(p["children"][0]["name"],p["children"][1]["name"]);
    assert_ne!(p["children"][0]["id"],p["children"][1]["id"]);
}
#[test]
fn modified_utf8_and_invalid_unicode() {
    let b=[b'A',0xc0,0x80,0xed,0xa0,0xbd,0xed,0xb8,0x80,0xf0,0x9f,0x98,0x80,0];
    let d=parse(root(vec![tag(8,&b,&text(&b))])); let p=page(&d,1,0,1).unwrap();
    assert_eq!(p["node"]["name"],"A\0😀😀\0"); assert_eq!(p["node"]["value"],"A\0😀😀\0");
    let invalid: &[&[u8]]=&[&[0x80],&[0xc0,0x81],&[0xc1,0x80],&[0xc2],&[0xe0,0x80,0x80],
        &[0xed,0xa0,0x80],&[0xed,0xb0,0x80],&[0xed,0xa0,0x80,b'x'],&[0xf0,0x80,0x80,0x80],
        &[0xf4,0x90,0x80,0x80],&[0xff]];
    for b in invalid {
        rejects(root(vec![tag(8,b"x",&text(b))])); rejects(root(vec![tag(1,b,&[1])]));
    }
    let mut b=vec![b'a';400]; b.push(255); rejects(root(vec![tag(8,b"x",&text(&b))]));
}
#[test]
fn truncation_nonfinite_and_versions() {
    for extra in [0,1] {
        let d=parse(root(vec![tag(8,"😀".repeat(128+extra).as_bytes(),&text("中".repeat(256+extra).as_bytes()))]));
        let p=page(&d,1,0,1).unwrap();
        assert_eq!(p["node"]["name"].as_str().unwrap().chars().count(),128);
        assert_eq!(p["node"]["value"].as_str().unwrap().chars().count(),256);
        assert_eq!(p["node"]["name_truncated"],extra==1); assert_eq!(p["node"]["value_truncated"],extra==1);
    }
    for (n,s) in [(f64::NAN,"NaN"),(f64::INFINITY,"Infinity"),(f64::NEG_INFINITY,"-Infinity")] {
        let d=parse(root(vec![tag(6,b"x",&n.to_be_bytes())])); assert_eq!(page(&d,1,0,1).unwrap()["node"]["value"],s);
    }
    let version=tag(3,b"DataVersion",&3953i32.to_be_bytes());
    assert_eq!(parse(root(vec![version.clone()])).data_version(),Some("3953".into()));
    let mut inner=version.clone(); inner.push(0);
    assert_eq!(parse(root(vec![tag(10,b"Data",&inner)])).data_version(),Some("3953".into()));
    assert_eq!(parse(root(vec![version.clone(),version,tag(10,b"Data",&inner)])).data_version(),None);
}
#[test]
fn cancellation_deadline_size_and_allocation_accounting() {
    let cancelled=AtomicBool::new(true); let active=AtomicBool::new(false);
    assert!(Document::parse(root(vec![]),&cancelled,Instant::now()).is_err());
    let old=Instant::now()-Duration::from_secs(4);
    assert!(Document::parse(root(vec![]),&active,old).is_err());
    rejects(vec![0;MAX_BYTES+1]);
    let mut b=root(vec![tag(1,b"x",&[1])]); b.reserve_exact(4096); let capacity=b.capacity(); let d=parse(b);
    assert!(d.page(0,0,1,&cancelled,Instant::now()).is_err()); assert!(d.page(0,0,1,&active,old).is_err());
    assert!(page(&d,0,0,1).is_ok());
    assert_eq!(d.memory_bytes(),size_of::<Document>()+capacity+d.nodes.capacity()*size_of::<Node>());
}

#[test]
fn large_actual_index_preorder_and_compact_memory() {
    let mut payload = vec![10];
    payload.extend(array(120_000, &vec![0;120_000]));
    let d = parse(root(vec![tag(9,b"many",&payload),tag(1,b"after",&[42])]));
    assert_eq!(size_of::<Node>(),24);
    assert_eq!(d.nodes.len(),120_003);
    assert!(d.nodes.capacity() <= 2*d.nodes.len());
    assert!(d.memory_bytes() < 7_000_000);
    let p = page(&d,1,119_998,100).unwrap();
    assert_eq!(p["children"].as_array().unwrap().len(),2);
    assert_eq!(p["children"][0]["name"],"[119998]");
    assert_eq!(p["children"][0]["id"],120_000);
    let p = page(&d,0,1,1).unwrap();
    assert_eq!(p["children"][0]["value"],"42");
    assert_eq!(p["children"][0]["id"],120_002);
}
#[test]
fn numeric_lists_virtual_pagination_all_widths() {
    for (kind, bytes, value) in [
        (1,vec![255],"-1"), (2,(-123i16).to_be_bytes().to_vec(),"-123"),
        (3,i32::MIN.to_be_bytes().to_vec(),"-2147483648"),
        (4,9_007_199_254_740_993i64.to_be_bytes().to_vec(),"9007199254740993"),
        (5,0.5f32.to_be_bytes().to_vec(),"0.5"), (6,f64::INFINITY.to_be_bytes().to_vec(),"Infinity")
    ] {
        let mut payload=vec![kind]; payload.extend(array(100_001,&bytes.repeat(100_001)));
        let d=parse(root(vec![tag(9,b"numbers",&payload),tag(1,b"after",&[7])]));
        assert_eq!(d.nodes.len(),3);
        let p=page(&d,1,99_999,100).unwrap();
        assert_eq!(p["total"],100_001);
        assert_eq!(p["children"].as_array().unwrap().len(),2);
        assert_eq!(p["children"][1]["name"],"[100000]");
        assert_eq!(p["children"][1]["value"],value);
        assert!(p["children"][1]["id"].is_null());
        assert!(p["next_offset"].is_null());
        assert_eq!(page(&d,0,1,1).unwrap()["children"][0]["id"],2);
    }
}
fn error(b: Vec<u8>) -> Error {
    Document::parse(b,&AtomicBool::new(false),Instant::now()).err().unwrap()
}
#[test]
fn distinct_budgets_and_list_minimum_validation() {
    assert_eq!(error(nested(65)).1,depth_budget().1);
    assert_eq!(error(vec![0;MAX_BYTES+1]).1,size_budget().1);
    let mut payload=vec![10]; payload.extend(array(MAX_NODES as i32,&vec![0;MAX_NODES]));
    assert_eq!(error(root(vec![tag(9,b"x",&payload)])).1,count_budget().1);
    // Truncation wins over count budget: no enormous speculative reserve.
    let mut payload=vec![10]; payload.extend(array(i32::MAX,&[]));
    assert_eq!(error(root(vec![tag(9,b"x",&payload)])).0,415);
    let messages=[depth_budget().1,count_budget().1,size_budget().1,allocation_budget().1];
    for i in 0..messages.len() { for j in i+1..messages.len() { assert_ne!(messages[i],messages[j]); } }
    // Numeric virtualization must not bypass the logical depth limit.
    for count in [0,1] {
        let mut b=vec![]; for _ in 0..63 { b.extend([10,0,0]); }
        let mut payload=vec![1]; payload.extend(array(count,&vec![0;count as usize]));
        b.extend(tag(9,b"x",&payload)); b.extend(vec![0;63]);
        if count==0 { parse(b); } else { assert_eq!(error(b).1,depth_budget().1); }
    }
}
#[test]
fn duplicate_data_version_and_fallback_semantics() {
    let version=tag(3,b"DataVersion",&3953i32.to_be_bytes());
    let mut inner=version.clone(); inner.push(0);
    let data=tag(10,b"Data",&inner);
    assert_eq!(parse(root(vec![data.clone(),data.clone()])).data_version(),None);
    assert_eq!(parse(root(vec![tag(1,b"DataVersion",&[1]),data.clone()])).data_version(),None);
    let mut duplicate=version.clone(); duplicate.extend(version.clone()); duplicate.push(0);
    assert_eq!(parse(root(vec![tag(10,b"Data",&duplicate)])).data_version(),None);
    assert_eq!(parse(root(vec![data.clone(),version.clone(),version.clone()])).data_version(),None);
    assert_eq!(parse(root(vec![data,version])).data_version(),Some("3953".into()));
}
/// Opt-in read-only audit of a raw/gzip/zlib Java NBT file. No writes or relaxed budgets.
/// NBT_AUDIT_FILE=/path/to/level.dat cargo test ... readonly_world_audit -- --ignored --nocapture
#[test]
#[ignore = "requires NBT_AUDIT_FILE pointing to a world NBT file"]
fn readonly_world_audit() {
    let path=std::env::var_os("NBT_AUDIT_FILE").expect("set NBT_AUDIT_FILE");
    use std::io::Read;
    use std::os::unix::fs::{OpenOptionsExt,MetadataExt};
    let file=std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(&path).unwrap();
    let before=file.metadata().unwrap();
    assert!(before.is_file() && before.nlink()==1 && before.len()<=super::super::INPUT_LIMIT);
    let mut bytes=Vec::new(); file.take(super::super::INPUT_LIMIT+1).read_to_end(&mut bytes).unwrap();
    let after=std::fs::symlink_metadata(&path).unwrap();
    assert_eq!((before.dev(),before.ino(),before.len(),before.mtime_nsec(),before.mtime(),before.ctime_nsec(),before.ctime()),
        (after.dev(),after.ino(),after.len(),after.mtime_nsec(),after.mtime(),after.ctime_nsec(),after.ctime()));
    assert!(bytes.len() as u64<=super::super::INPUT_LIMIT);
    let started=Instant::now(); let cancel=AtomicBool::new(false);
    let (bytes, _) = super::super::decode(bytes,None,&cancel,started).unwrap();
    let decoded=bytes.len();
    let d=Document::parse(bytes,&cancel,started).unwrap();
    eprintln!("decoded_bytes={decoded} indexed_nodes={} index_capacity={} retained_bytes={} elapsed={:?} DataVersion={:?}",
        d.nodes.len(),d.nodes.capacity(),d.memory_bytes(),started.elapsed(),d.data_version());
    assert_eq!(size_of::<Node>(),24);
    let mut ends=Vec::new(); let mut max_depth=0; let mut logical=d.nodes.len();
    for (id,n) in d.nodes.iter().enumerate() {
        while ends.last().is_some_and(|end| *end <= id as u32) { ends.pop(); }
        let depth=ends.len()+1;
        max_depth=max_depth.max(depth);
        if n.kind()==9 && n.numeric().is_some() {
            logical+=n.count();
            if n.count()!=0 { max_depth=max_depth.max(depth+1); }
        }
        if n.next as usize > id+1 { ends.push(n.next); }
    }
    eprintln!("logical_tags={logical} max_depth={max_depth}");
    assert!(max_depth<=MAX_DEPTH);
    if let Some((id,n))=d.nodes.iter().enumerate().filter(|(_,n)|n.kind()==9 && n.numeric().is_none()).max_by_key(|(_,n)|n.count) {
        if n.count()>100 {
            let offset=(n.count()-1)/100*100;
            let page=d.page(id,offset,100,&cancel,Instant::now()).unwrap();
            let children=page["children"].as_array().unwrap();
            assert_eq!(children.last().unwrap()["name"],format!("[{}]",n.count()-1));
            assert!(page["next_offset"].is_null());
            eprintln!("largest_list={} last_page_offset={offset} returned={} last_name={}",n.count(),children.len(),children.last().unwrap()["name"]);
        }
    }
}

#[test]
fn preorder_skips_nonempty_subtrees_and_preserves_list_names() {
    let mut compound=tag(8,b"inside",&text(b"value")); compound.push(0);
    let mut list=vec![10]; list.extend(array(2,&compound.repeat(2)));
    let d=parse(root(vec![tag(9,b"list",&list),tag(1,b"last",&[9])]));
    assert_eq!(d.nodes.len(),7);
    assert_eq!(page(&d,0,1,1).unwrap()["children"][0]["id"],6);
    let p=page(&d,1,1,1).unwrap();
    assert_eq!(p["children"][0]["id"],4);
    assert_eq!(p["children"][0]["name"],"[1]");
    assert_eq!(page(&d,4,0,1).unwrap()["children"][0]["value"],"value");
    assert_eq!(d.nodes[0].next,7);
    assert_eq!(d.nodes[1].next,6);
    assert_eq!(d.nodes[2].next,4);
}
