//! Build a small set of splices in ORIGINAL document coordinates. Thus moving
//! to the gap before/after oneself is a no-op, and later siblings never shift a
//! client-specified insertion position. Never persist indices from the result.
use super::*;

type Patch = (Range<usize>, Vec<u8>);
fn bad() -> Error {
    Error(400, "无效的 NBT 结构编辑参数")
}
fn kind_of(tag: Option<&str>) -> Result<u8> {
    (1..=12).find(|k| Some(tag_name(*k)) == tag).ok_or_else(bad)
}
struct Entry {
    kind: u8,
    parent: Option<usize>,
    name: Option<Range<usize>>, // encoded string bytes, excluding u16 length
    full: Range<usize>,
    payload: Range<usize>,
}
impl Node {
    fn payload_start(&self) -> usize {
        // scan() records the first content byte, skipping length/element headers.
        self.body as usize
            - match self.kind() {
                7 | 11 | 12 => 4,
                8 => 2,
                9 => 5,
                _ => 0,
            }
    }
    fn entry_start(&self) -> usize {
        if self.kind & INDEX_NAME == 0 {
            self.name as usize - 3
        } else {
            self.payload_start()
        }
    }
}
struct Plan<'a> {
    doc: &'a Document,
    cancel: &'a AtomicBool,
    started: Instant,
    patches: Vec<Patch>,
}
impl Plan<'_> {
    fn check(&self) -> Result<()> {
        check(self.cancel, self.started)
    }
    fn entry(&self, id: usize, index: Option<usize>) -> Result<Entry> {
        let n = self.doc.nodes.get(id).ok_or_else(bad)?;
        if let Some(i) = index {
            let k = n.numeric().ok_or_else(bad)?;
            if i >= n.count() {
                return Err(bad());
            }
            let start = n.body as usize + i * width(k);
            let r = start..start + width(k);
            return Ok(Entry {
                kind: k,
                parent: Some(id),
                name: None,
                full: r.clone(),
                payload: r,
            });
        }
        // Skip completed sibling subtrees in preorder; only ancestors enclose id.
        let mut parent = None;
        let mut pos = 0;
        while pos < id {
            self.check()?;
            let next = self.doc.nodes[pos].next as usize;
            if next > id {
                parent = Some(pos);
                pos += 1;
            } else {
                pos = next;
            }
        }
        Ok(Entry {
            kind: n.kind(),
            parent,
            name: (n.kind & INDEX_NAME == 0).then(|| n.name as usize..n.name as usize + n.name_len as usize),
            full: n.entry_start()..n.end as usize,
            payload: n.payload_start()..n.end as usize,
        })
    }
    fn gap(&self, id: usize, at: Option<usize>) -> Result<usize> {
        let n = &self.doc.nodes[id];
        if !matches!(n.kind(), 7 | 9 | 10 | 11 | 12) {
            return Err(bad());
        }
        let at = at.unwrap_or(n.count());
        if at > n.count() {
            return Err(bad());
        }
        if at == n.count() {
            return Ok(n.end as usize - usize::from(n.kind() == 10));
        }
        if let Some(k) = n.numeric() {
            return Ok(n.body as usize + at * width(k));
        }
        let mut child = id + 1;
        for _ in 0..at {
            self.check()?;
            child = self.doc.nodes[child].next as usize;
        }
        Ok(self.doc.nodes[child].entry_start())
    }
    // Compare decoded names: the reader accepts BOTH standard and modified UTF-8.
    fn unique_name(&self, parent: usize, name: &[u8], skip: Option<usize>) -> Result<()> {
        let mut child = parent + 1;
        while child < self.doc.nodes[parent].next as usize {
            self.check()?;
            let n = &self.doc.nodes[child];
            if Some(child) != skip {
                let other = &self.doc.bytes[n.name as usize..n.name as usize + n.name_len as usize];
                let mut a = TextDecoder {
                    bytes: name,
                    position: 0,
                };
                let mut b = TextDecoder {
                    bytes: other,
                    position: 0,
                };
                loop {
                    let l = a.next()?;
                    if l != b.next()? {
                        break;
                    }
                    if l.is_none() {
                        return Err(Error(400, "复合标签已含同名子项"));
                    }
                }
            }
            child = n.next as usize;
        }
        Ok(())
    }
    fn count_delta(&mut self, parent: usize, delta: i32) {
        let n = &self.doc.nodes[parent];
        if n.kind() != 10 {
            let end = n.body as usize;
            self.patches
                .push((end - 4..end, (n.count() as i32 + delta).to_be_bytes().to_vec()));
        }
    }
    fn sequence_type(&mut self, dest: usize, k: u8) -> Result<()> {
        let n = &self.doc.nodes[dest];
        if n.kind() == 10 {
            return Ok(());
        }
        if n.kind() == 9 && n.element == 0 && n.count() == 0 {
            let pos = n.payload_start();
            self.patches.push((pos..pos + 1, vec![k]));
        } else if Some(k) != n.numeric().or_else(|| (n.kind() == 9).then_some(n.element)) {
            return Err(Error(400, "列表或数组元素类型不匹配"));
        }
        Ok(())
    }
    fn insert(&mut self, e: &Edit, op: &str) -> Result<()> {
        if e.index.is_some() {
            return Err(bad());
        }
        let gap = self.gap(e.node, e.at)?;
        let moving = op == "move";
        let src = if op == "insert" {
            None
        } else {
            let id = e.source_node.ok_or_else(bad)?;
            let s = self.entry(id, e.source_index)?;
            if e.source_index.is_none() && (id..self.doc.nodes[id].next as usize).contains(&e.node) {
                return Err(Error(400, "不能复制或移动到自身或后代"));
            }
            Some(s)
        };
        use std::borrow::Cow;
        let (k, payload): (u8, Cow<[u8]>) = match &src {
            Some(s) => {
                if e.tag.as_deref().is_some_and(|t| t != tag_name(s.kind)) {
                    return Err(bad());
                }
                (s.kind, Cow::Borrowed(&self.doc.bytes[s.payload.clone()]))
            }
            None => {
                let k = kind_of(e.tag.as_deref())?;
                (k, Cow::Owned(fresh_payload(k, e.value.as_deref())?))
            }
        };
        self.sequence_type(e.node, k)?;
        let mut entry = Vec::new();
        if self.doc.nodes[e.node].kind() == 10 {
            let named = match e.name.as_deref() {
                Some(s) => modified_utf8(s)?,
                None => {
                    let name = src
                        .as_ref()
                        .and_then(|s| s.name.as_ref())
                        .ok_or(Error(400, "需要子项名称"))?;
                    self.doc.bytes[name.start - 2..name.end].to_vec()
                }
            };
            self.unique_name(
                e.node,
                &named[2..],
                if moving && e.source_index.is_none() {
                    e.source_node
                } else {
                    None
                },
            )?;
            entry.push(k);
            entry.extend(named);
        } else if e.name.is_some() {
            return Err(bad());
        }
        let removed = src.as_ref().filter(|_| moving).map_or(0, |s| s.full.len());
        if self.doc.bytes.len() - removed + entry.len() + payload.len() > MAX_BYTES {
            return Err(size_budget());
        }
        entry
            .try_reserve_exact(payload.len())
            .map_err(|_| allocation_budget())?;
        entry.extend_from_slice(&payload);
        self.patches.push((gap..gap, entry));
        if moving {
            let s = src.ok_or_else(bad)?;
            let parent = s.parent.ok_or_else(bad)?;
            self.patches.push((s.full, Vec::new()));
            if parent == e.node {
                return Ok(());
            }
            self.count_delta(parent, -1);
        }
        self.count_delta(e.node, 1);
        Ok(())
    }
    fn apply(mut self) -> Result<Vec<u8>> {
        self.patches.sort_by_key(|(r, _)| (r.start, r.end)); // insert before deletion at same position
        let mut size = self.doc.bytes.len();
        let mut prev = 0;
        for (r, v) in &self.patches {
            if r.start < prev || r.end > self.doc.bytes.len() {
                return Err(bad());
            }
            prev = r.end;
            size = size
                .checked_sub(r.len())
                .and_then(|s| s.checked_add(v.len()))
                .ok_or_else(size_budget)?;
        }
        if size > MAX_BYTES {
            return Err(size_budget());
        }
        let mut out = Vec::new();
        out.try_reserve_exact(size).map_err(|_| allocation_budget())?;
        prev = 0;
        for (r, v) in self.patches {
            check(self.cancel, self.started)?;
            out.extend_from_slice(&self.doc.bytes[prev..r.start]);
            out.extend(v);
            prev = r.end;
        }
        out.extend_from_slice(&self.doc.bytes[prev..]);
        // Recompute indexes and enforce depth, count, byte, time and decoding
        // budgets before any compression, backup, or atomic replacement.
        Ok(Document::parse(out, self.cancel, self.started)?.bytes)
    }
}
impl Document {
    pub(in crate::instance_files::nbt) fn edited_bytes(
        &self,
        e: &Edit,
        cancel: &AtomicBool,
        started: Instant,
    ) -> Result<Vec<u8>> {
        let mut plan = Plan {
            doc: self,
            cancel,
            started,
            patches: Vec::with_capacity(5),
        };
        plan.check()?;
        let op = e.op.as_deref().unwrap_or("set");
        let t = plan.entry(e.node, e.index)?;
        if !matches!(op, "insert" | "move" | "copy") && e.at.is_some()
            || !matches!(op, "move" | "copy") && (e.source_node.is_some() || e.source_index.is_some())
            || !matches!(op, "rename" | "insert" | "move" | "copy") && e.name.is_some()
        {
            return Err(bad());
        }
        if matches!(op, "rename" | "remove") && e.tag.as_deref().is_some_and(|s| s != tag_name(t.kind)) {
            return Err(bad());
        }
        match op {
            "set" => {
                if !matches!(t.kind, 1..=6 | 8)
                    || e.tag.as_deref().is_some_and(|s| s != tag_name(t.kind))
                    || e.value.is_none()
                {
                    return Err(bad());
                }
                plan.patches
                    .push((t.payload, fresh_payload(t.kind, e.value.as_deref())?));
            }
            "replace" => {
                let k = kind_of(e.tag.as_deref())?;
                if let Some(parent) = t.parent {
                    plan.sequence_type(parent, k)?;
                } else if k != 10 {
                    return Err(bad());
                }
                if t.name.is_some() {
                    plan.patches.push((t.full.start..t.full.start + 1, vec![k]));
                }
                let mut payload = fresh_payload(k, e.value.as_deref())?;
                // Clearing a typed List does not change its declared element type.
                if k == 9 && t.kind == 9 {
                    payload[0] = self.nodes[e.node].element;
                }
                plan.patches.push((t.payload, payload));
            }
            "rename" => {
                let name = t.name.ok_or_else(bad)?;
                let encoded = modified_utf8(e.name.as_deref().ok_or_else(bad)?)?;
                if let Some(parent) = t.parent {
                    plan.unique_name(parent, &encoded[2..], Some(e.node))?;
                }
                plan.patches.push((name.start - 2..name.end, encoded));
            }
            "remove" => {
                let parent = t.parent.ok_or_else(bad)?;
                plan.count_delta(parent, -1);
                plan.patches.push((t.full, Vec::new()));
            }
            "copy" | "move" | "insert" => plan.insert(e, op)?,
            _ => return Err(bad()),
        }
        plan.apply()
    }
}
