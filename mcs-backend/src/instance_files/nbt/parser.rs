//! Bounded Java big-endian NBT with a flat preorder index and virtual numeric sequences.
use crate::instance_files::{Error, Result};
use serde_json::{json, Value};
use std::{mem::size_of, ops::Range, sync::atomic::{AtomicBool, Ordering}, time::{Duration, Instant}};
mod edit;

const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_NODES: usize = 2_000_000;
const INDEX_NAME: u8 = 0x80;
fn malformed() -> Error { Error(415, "不是受支持的 Java 大端 NBT，或数据已损坏") }
fn depth_budget() -> Error { Error(413, "NBT 深度超过预览预算") }
fn count_budget() -> Error { Error(413, "NBT 索引节点数超过预览预算") }
fn size_budget() -> Error { Error(413, "NBT 解码大小超过预览预算") }
fn allocation_budget() -> Error { Error(413, "NBT 索引内存分配失败") }
pub(super) fn check(cancel: &AtomicBool, started: Instant) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { return Err(Error(499, "NBT 读取已取消")); }
    if started.elapsed() >= Duration::from_secs(3) { return Err(Error(408, "NBT 解析超时")); }
    Ok(())
}
/// All offsets fit u32 under MAX_BYTES. `next` is the exclusive subtree end;
/// the first actual child is id + 1. Names of List children encode their index.
#[derive(Debug)]
#[repr(C)]
struct Node { name: u32, body: u32, end: u32, next: u32, count: u32, name_len: u16, kind: u8, element: u8 }
impl Node {
    fn kind(&self) -> u8 { self.kind & !INDEX_NAME }
    fn count(&self) -> usize { self.count as usize }
    fn body(&self) -> Range<usize> { self.body as usize..self.end as usize }
    fn numeric(&self) -> Option<u8> {
        match self.kind() { 7 => Some(1), 11 => Some(3), 12 => Some(4),
            9 if (1..=6).contains(&self.element) => Some(self.element), _ => None }
    }
}
fn width(kind: u8) -> usize { match kind { 1 => 1, 2 => 2, 3 | 5 => 4, _ => 8 } }
pub struct Document { bytes: Vec<u8>, nodes: Vec<Node> }
impl Document {
    pub fn parse(bytes: Vec<u8>, cancel: &AtomicBool, started: Instant) -> Result<Self> {
        check(cancel, started)?;
        if bytes.len() > MAX_BYTES { return Err(size_budget()); }
        let nodes = {
            let mut p = Parser { bytes: &bytes, position: 0, nodes: Vec::new(), cancel, started };
            if p.byte()? != 10 { return Err(malformed()); }
            let name = p.string()?;
            p.scan(name)?;
            if p.position != bytes.len() { return Err(malformed()); }
            check(cancel, started)?;
            p.nodes
        };
        Ok(Self { bytes, nodes })
    }
    pub fn page(&self, id: usize, offset: usize, limit: usize, cancel: &AtomicBool, started: Instant) -> Result<Value> {
        check(cancel, started)?;
        if limit == 0 || limit > 100 { return Err(Error(400, "NBT 分页大小必须为 1–100")); }
        let n = self.nodes.get(id).ok_or(Error(404, "NBT 节点不存在"))?;
        let total = n.count();
        if offset > total { return Err(Error(400, "NBT 分页位置无效")); }
        let end = offset + limit.min(total - offset);
        let mut children = Vec::with_capacity(end - offset);
        if let Some(kind) = n.numeric() {
            for i in offset..end {
                check(cancel, started)?;
                let start = n.body as usize + i * width(kind);
                children.push(json!({"id":null,"name":format!("[{i}]"),"name_truncated":false,
                    "tag":tag_name(kind),"value":number(kind, &self.bytes[start..start+width(kind)])?,
                    "value_truncated":false,"count":0}));
            }
        } else {
            let mut child = id + 1;
            for i in 0..end {
                check(cancel, started)?;
                if i >= offset { children.push(self.view(child)?); }
                child = self.nodes[child].next as usize;
            }
        }
        let value = json!({"node":self.view(id)?,"children":children,"offset":offset,"total":total,
            "next_offset":if end < total { Some(end) } else { None }});
        check(cancel, started)?;
        Ok(value)
    }
    fn view(&self, id: usize) -> Result<Value> {
        let n = &self.nodes[id];
        let (name, name_truncated) = if n.kind & INDEX_NAME != 0 { (format!("[{}]", n.name), false) }
            else { display(&self.bytes[n.name as usize..n.name as usize+n.name_len as usize], 128)? };
        let (value, value_truncated) = match n.kind() {
            1..=6 => (Some(number(n.kind(), &self.bytes[n.body()])?), false),
            8 => { let (s, truncated) = display(&self.bytes[n.body()], 256)?; (Some(s), truncated) }
            _ => (None, false),
        };
        let mut view = json!({"id":id,"name":name,"name_truncated":name_truncated,"tag":tag_name(n.kind()),
            "value":value,"value_truncated":value_truncated,"count":n.count()});
        if n.kind() == 9 { view["element_tag"] = json!(tag_name(n.element)); }
        Ok(view)
    }
    /// Retained allocation capacities; excludes allocator metadata and temporary JSON/scan stack.
    pub fn memory_bytes(&self) -> usize {
        size_of::<Self>() + self.bytes.capacity() + self.nodes.capacity() * size_of::<Node>()
    }
    /// Only exact, unique Int tags; a root key (even invalid/duplicate) blocks fallback.
    pub fn data_version(&self) -> Option<String> {
        fn named(doc: &Document, parent: usize, name: &[u8]) -> (usize, Option<usize>) {
            let mut hits = 0; let mut found = None; let mut id = parent + 1;
            while id < doc.nodes[parent].next as usize {
                let n = &doc.nodes[id];
                if n.kind & INDEX_NAME == 0 && &doc.bytes[n.name as usize..n.name as usize+n.name_len as usize] == name {
                    hits += 1; found = Some(id);
                }
                id = n.next as usize;
            }
            (hits, if hits == 1 { found } else { None })
        }
        let (hits, root_version) = named(self, 0, b"DataVersion");
        let id = if hits != 0 { root_version? } else {
            let data = named(self, 0, b"Data").1?;
            if self.nodes[data].kind() != 10 { return None; }
            named(self, data, b"DataVersion").1?
        };
        let n = &self.nodes[id];
        if n.kind() != 3 { return None; }
        number(3, &self.bytes[n.body()]).ok()
    }
}
struct Parser<'a> {
    bytes: &'a [u8], position: usize, nodes: Vec<Node>, cancel: &'a AtomicBool, started: Instant,
}
#[derive(Clone, Copy, Default)]
struct Frame { id: usize, index: u32 }
impl Parser<'_> {
    fn take(&mut self, count: usize) -> Result<Range<usize>> {
        let end = self.position.checked_add(count).ok_or_else(malformed)?;
        if end > self.bytes.len() { return Err(malformed()); }
        let range = self.position..end;
        self.position = end;
        Ok(range)
    }
    fn byte(&mut self) -> Result<u8> { let r = self.take(1)?; Ok(self.bytes[r.start]) }
    fn length(&mut self) -> Result<usize> {
        let r = self.take(4)?;
        let n = i32::from_be_bytes(fixed(&self.bytes[r])?);
        usize::try_from(n).map_err(|_| malformed())
    }
    fn string(&mut self) -> Result<Range<usize>> {
        let r = self.take(2)?;
        let len = u16::from_be_bytes(fixed(&self.bytes[r])?) as usize;
        let r = self.take(len)?;
        let mut decoder = TextDecoder { bytes: &self.bytes[r.clone()], position: 0 };
        let mut count = 0;
        loop {
            if count % 256 == 0 { check(self.cancel, self.started)?; }
            if decoder.next()?.is_none() { break; }
            count += 1;
        }
        Ok(r)
    }
    fn push(&mut self, node: Node) -> Result<usize> {
        if self.nodes.len() >= MAX_NODES { return Err(count_budget()); }
        if self.nodes.len() == self.nodes.capacity() {
            let target = self.nodes.capacity().saturating_mul(2).max(256).min(MAX_NODES);
            self.nodes.try_reserve_exact(target - self.nodes.len()).map_err(|_| allocation_budget())?;
        }
        let id = self.nodes.len(); self.nodes.push(node); Ok(id)
    }
    // Fixed-size explicit stack: no recursive scanning or per-container allocation.
    fn scan(&mut self, root_name: Range<usize>) -> Result<()> {
        let mut stack = [Frame::default(); MAX_DEPTH];
        let mut depth = 0;
        let mut pending = Some((10, root_name.start as u32, root_name.len() as u16));
        loop {
            check(self.cancel, self.started)?;
            if let Some((kind, name, name_len)) = pending.take() {
                if depth == MAX_DEPTH { return Err(depth_budget()); }
                let k = kind & !INDEX_NAME;
                let id = self.push(Node { kind, name, name_len, body: self.position as u32,
                    end: self.position as u32, next: 0, count: 0, element: 0 })?;
                let mut container = false;
                let body = match k {
                    1..=6 => self.take(width(k))?,
                    7 | 11 | 12 => {
                        let count = self.length()?;
                        let element = match k { 7 => 1, 11 => 3, _ => 4 };
                        let body = self.take(count.checked_mul(width(element)).ok_or_else(malformed)?)?;
                        self.nodes[id].count = count as u32; body
                    }
                    8 => self.string()?,
                    9 => {
                        let element = self.byte()?;
                        let count = self.length()?;
                        if element > 12 || (element == 0 && count != 0) { return Err(malformed()); }
                        let minimum = match element { 0 => 0, 1 | 10 => 1, 2 | 8 => 2, 9 => 5, 4 | 6 => 8, _ => 4 };
                        // Validate available bytes before any count-based allocation/budget check.
                        let size = count.checked_mul(minimum).ok_or_else(malformed)?;
                        if size > self.bytes.len() - self.position { return Err(malformed()); }
                        if count != 0 && depth + 1 == MAX_DEPTH { return Err(depth_budget()); }
                        self.nodes[id].count = count as u32;
                        self.nodes[id].element = element;
                        if (1..=6).contains(&element) { self.take(size)? } else {
                            if count > MAX_NODES - self.nodes.len() { return Err(count_budget()); }
                            container = true; self.position..self.position
                        }
                    }
                    10 => { container = true; self.position..self.position }
                    _ => return Err(malformed()),
                };
                self.nodes[id].body = body.start as u32;
                self.nodes[id].end = body.end as u32;
                if container { stack[depth] = Frame { id, index: 0 }; depth += 1; }
                else { self.nodes[id].next = self.nodes.len() as u32; }
            }
            if depth == 0 { break; }
            let frame = &mut stack[depth - 1];
            let id = frame.id;
            if self.nodes[id].kind() == 10 {
                let kind = self.byte()?;
                if kind != 0 {
                    if kind > 12 { return Err(malformed()); }
                    let name = self.string()?;
                    self.nodes[id].count += 1;
                    pending = Some((kind, name.start as u32, name.len() as u16));
                    continue;
                }
            } else if frame.index < self.nodes[id].count {
                pending = Some((self.nodes[id].element | INDEX_NAME, frame.index, 0));
                frame.index += 1;
                continue;
            }
            self.nodes[id].end = self.position as u32;
            self.nodes[id].next = self.nodes.len() as u32;
            depth -= 1;
        }
        Ok(())
    }
}
fn tag_name(kind: u8) -> &'static str {
    ["End", "Byte", "Short", "Int", "Long", "Float", "Double", "ByteArray", "String", "List", "Compound", "IntArray", "LongArray"][kind as usize]
}
fn fixed<const N: usize>(bytes: &[u8]) -> Result<[u8; N]> { bytes.try_into().map_err(|_| malformed()) }
fn number(kind: u8, bytes: &[u8]) -> Result<String> {
    Ok(match kind {
        1 => i8::from_be_bytes(fixed(bytes)?).to_string(),
        2 => i16::from_be_bytes(fixed(bytes)?).to_string(),
        3 => i32::from_be_bytes(fixed(bytes)?).to_string(),
        4 => i64::from_be_bytes(fixed(bytes)?).to_string(),
        5 => {
            let n = f32::from_be_bytes(fixed(bytes)?);
            if n.is_finite() { n.to_string() } else { float(n as f64) }
        }
        6 => float(f64::from_be_bytes(fixed(bytes)?)),
        _ => return Err(malformed()),
    })
}
fn float(n: f64) -> String {
    if n.is_nan() { "NaN".into() } else if n == f64::INFINITY { "Infinity".into() }
    else if n == f64::NEG_INFINITY { "-Infinity".into() } else { n.to_string() }
}
/// Union of strict UTF-8 and Java modified UTF-8; rejects other overlong forms.
struct TextDecoder<'a> { bytes: &'a [u8], position: usize }
impl TextDecoder<'_> {
    fn continuation(&mut self) -> Result<u32> {
        let b = *self.bytes.get(self.position).ok_or_else(malformed)?;
        if b & 0xc0 != 0x80 { return Err(malformed()); }
        self.position += 1;
        Ok(u32::from(b & 0x3f))
    }
    fn unit(&mut self) -> Result<u32> {
        let b = *self.bytes.get(self.position).ok_or_else(malformed)?;
        self.position += 1;
        match b {
            0..=0x7f => Ok(u32::from(b)),
            0xc0 => if self.continuation()? == 0 { Ok(0) } else { Err(malformed()) },
            0xc2..=0xdf => Ok((u32::from(b & 0x1f) << 6) | self.continuation()?),
            0xe0..=0xef => {
                let n = (u32::from(b & 15) << 12) | (self.continuation()? << 6) | self.continuation()?;
                if n < 0x800 { Err(malformed()) } else { Ok(n) }
            }
            0xf0..=0xf4 => {
                let n = (u32::from(b & 7) << 18) | (self.continuation()? << 12) | (self.continuation()? << 6) | self.continuation()?;
                if (0x10000..=0x10ffff).contains(&n) { Ok(n) } else { Err(malformed()) }
            }
            _ => Err(malformed()),
        }
    }
    fn next(&mut self) -> Result<Option<char>> {
        if self.position == self.bytes.len() { return Ok(None); }
        let first = self.unit()?;
        let scalar = if (0xd800..=0xdbff).contains(&first) {
            let low = self.unit()?;
            if !(0xdc00..=0xdfff).contains(&low) { return Err(malformed()); }
            0x10000 + ((first - 0xd800) << 10) + low - 0xdc00
        } else { first };
        char::from_u32(scalar).map(Some).ok_or_else(malformed)
    }
}
fn display(bytes: &[u8], max: usize) -> Result<(String, bool)> {
    let mut decoder = TextDecoder { bytes, position: 0 };
    let mut out = String::with_capacity(bytes.len().min(max * 4));
    for _ in 0..max {
        match decoder.next()? { Some(c) => out.push(c), None => return Ok((out, false)) }
    }
    Ok((out, decoder.position < bytes.len()))
}

#[cfg(test)]
mod tests;
