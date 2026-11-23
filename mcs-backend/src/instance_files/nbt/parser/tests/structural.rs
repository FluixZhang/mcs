use super::*;
use crate::instance_files::nbt::Edit;

// Exercise the same serde contract as the endpoints, including omitted values.
fn request(op: Value) -> Edit {
    let mut wire = json!({"path":"x.dat", "expected_revision":"rev", "snapshot":"preview", "node":0});
    for (k, v) in op.as_object().unwrap() {
        wire[k] = v.clone();
    }
    serde_json::from_value(wire).unwrap()
}
fn run(d: &Document, op: Value) -> Result<Vec<u8>> {
    d.edited_bytes(&request(op), &AtomicBool::new(false), Instant::now())
}
fn children(d: &Document, id: usize) -> Vec<Value> {
    page(d, id, 0, 100).unwrap()["children"]
        .as_array()
        .unwrap()
        .clone()
}
fn names(d: &Document) -> Vec<String> {
    children(d, 0)
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect()
}
fn seq(kind: u8, data: &[u8], count: i32) -> Vec<u8> {
    let mut v = vec![kind];
    v.extend(array(count, data));
    v
}

#[test]
fn list_contract_empty_typed_replace_and_reparse() {
    let doc = parse(root(vec![tag(9, b"q", &seq(0, &[], 0))]));
    assert_eq!(doc.view(1).unwrap()["element_tag"], "End");
    let d = parse(run(&doc, json!({"op":"insert","node":1,"tag":"String"})).unwrap());
    assert_eq!(d.view(1).unwrap()["element_tag"], "String");
    assert_eq!(children(&d, 1)[0]["value"], "");
    assert!(run(&d, json!({"op":"replace","node":2,"tag":"Int","value":"2"})).is_err());
    let d = parse(run(&d, json!({"op":"replace","node":2,"tag":"String","value":"🎉"})).unwrap());
    assert_eq!(children(&d, 1)[0]["value"], "🎉");
    let d = parse(run(&d, json!({"op":"remove","node":2})).unwrap());
    assert_eq!(d.view(1).unwrap()["element_tag"], "String");
    assert!(run(&d, json!({"op":"insert","node":1,"tag":"Long","value":"7"})).is_err());
    for (tag_name, kind) in [
        ("Compound", 10),
        ("ByteArray", 7),
        ("IntArray", 11),
        ("LongArray", 12),
        ("List", 9),
    ] {
        let d = parse(run(&d, json!({"op":"replace","node":1,"tag":tag_name})).unwrap());
        assert_eq!(d.nodes[1].kind(), kind);
        assert_eq!(d.nodes[1].count(), 0);
        assert_eq!(d.view(1).unwrap()["name"], "q");
        if kind == 9 {
            assert_eq!(d.view(1).unwrap()["element_tag"], "String");
        }
    }
}

#[test]
fn compound_pre_edit_gaps_reorder_rename_and_duplicate_equivalence() {
    let d = parse(root(vec![
        tag(1, b"a", &[1]),
        tag(1, b"b", &[2]),
        tag(1, b"c", &[3]),
        tag(1, b"\0", &[4]),
    ]));
    for (gap, expected) in [
        (0, vec!["b", "a", "c", "\0"]),
        (1, vec!["a", "b", "c", "\0"]),
        (2, vec!["a", "b", "c", "\0"]),
        (3, vec!["a", "c", "b", "\0"]),
        (4, vec!["a", "c", "\0", "b"]),
    ] {
        let changed = parse(run(&d, json!({"op":"move","source_node":2,"at":gap})).unwrap());
        assert_eq!(names(&changed), expected);
    }
    let changed = parse(run(&d, json!({"op":"rename","name":"new root"})).unwrap());
    assert_eq!(changed.view(0).unwrap()["name"], "new root");
    let changed = parse(run(&d, json!({"op":"insert","at":1,"tag":"List","name":"q"})).unwrap());
    assert_eq!(names(&changed), ["a", "q", "b", "c", "\0"]);
    // Reject names equivalent under UTF-8 and Java modified UTF-8, not just identical bytes.
    for op in [
        json!({"op":"rename","node":1,"name":"\0"}),
        json!({"op":"insert","tag":"List","name":"\0"}),
        json!({"op":"copy","source_node":1}),
        json!({"op":"move","source_node":1,"name":"b"}),
    ] {
        assert!(run(&d, op).is_err());
    }
    assert_eq!(
        names(&parse(
            run(&d, json!({"op":"copy","source_node":1,"name":"A"})).unwrap()
        )),
        ["a", "b", "c", "\0", "A"]
    );
}

#[test]
fn move_across_lists_and_virtual_arrays() {
    // IDs: 1 array (virtual), 2 compound, 3 list (virtual), 4 list of Compound, 5 its child.
    let d = parse(root(vec![
        tag(7, b"bytes", &array(3, &[11, 22, 33])),
        tag(10, b"c", &[0]),
        tag(9, b"nums", &seq(1, &[44], 1)),
        tag(9, b"cs", &seq(10, &[0], 1)),
    ]));
    let moved = parse(
        run(
            &d,
            json!({"op":"move","node":3,"source_node":1,"source_index":1,"at":0}),
        )
        .unwrap(),
    );
    assert_eq!(children(&moved, 1).len(), 2);
    assert_eq!(children(&moved, 3)[0]["value"], "22");
    let moved = parse(run(&d, json!({"op":"move","node":1,"source_node":1,"source_index":0})).unwrap());
    assert_eq!(
        children(&moved, 1)
            .iter()
            .map(|v| v["value"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["22", "33", "11"]
    );
    let moved = parse(
        run(
            &d,
            json!({"op":"move","node":2,"source_node":1,"source_index":2,"name":"byte"}),
        )
        .unwrap(),
    );
    assert_eq!(children(&moved, 2)[0]["value"], "33");
    let moved = parse(run(&d, json!({"op":"move","node":4,"source_node":2,"at":0})).unwrap());
    assert_eq!(names(&moved), ["bytes", "nums", "cs"]);
    assert_eq!(children(&moved, 3).len(), 2);
    let moved = parse(run(&d, json!({"op":"move","node":2,"source_node":5,"name":"child"})).unwrap());
    assert_eq!(children(&moved, 2)[0]["name"], "child");
    assert_eq!(moved.nodes[5].count(), 0);
    assert_eq!(
        run(&d, json!({"op":"move","node":4,"source_node":5})).unwrap(),
        d.bytes
    );
    for op in [
        json!({"op":"rename","node":1,"index":1,"name":"x"}),
        json!({"op":"replace","node":1,"index":1,"tag":"Short","value":"3"}),
        json!({"op":"move","node":2,"source_node":1,"source_index":2}),
        json!({"op":"copy","node":5,"source_node":4}),
        json!({"op":"move","node":5,"source_node":5}),
        json!({"op":"move","node":1,"source_node":2}),
    ] {
        assert!(run(&d, op).is_err());
    }
}

#[test]
fn invalid_requests_budgets_and_root_guard() {
    let d = parse(root(vec![tag(3, b"x", &42i32.to_be_bytes())]));
    for op in [
        json!({"op":"remove"}),
        json!({"op":"replace","tag":"List"}),
        json!({"op":"other"}),
        json!({"op":"insert","node":1,"tag":"Int"}),
        json!({"op":"insert","tag":"Float","value":"inf","name":"f"}),
        json!({"op":"insert","tag":"Long","name":"f"}),
        json!({"op":"insert","tag":"Int","value":"2","at":usize::MAX,"name":"f"}),
        json!({"op":"remove","index":0}),
        json!({"op":"copy","source_node":usize::MAX}),
        json!({"op":"copy"}),
        json!({"op":"move","source_node":0}),
        json!({"node":1}),
        json!({"op":"insert","tag":"End","name":"e"}),
    ] {
        assert!(run(&d, op.clone()).is_err(), "{op}");
    }
    assert_eq!(
        run(&d, json!({"op":"replace","tag":"Compound"})).unwrap(),
        root(vec![])
    );
    let deep = parse(nested(MAX_DEPTH));
    assert_eq!(
        run(
            &deep,
            json!({"op":"insert","node":MAX_DEPTH-1,"name":"x","tag":"Compound"})
        )
        .unwrap_err()
        .0,
        413
    );
    assert_eq!(
        d.edited_bytes(
            &request(json!({"op":"remove","node":1})),
            &AtomicBool::new(true),
            Instant::now()
        )
        .unwrap_err()
        .0,
        499
    );
}
