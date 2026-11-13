//! Bounded Java big-endian NBT; arrays borrow byte ranges rather than creating nodes.
use crate::instance_files::{Error, Result};
use serde_json::{json, Value};
use std::{mem::size_of, ops::Range, sync::atomic::{AtomicBool, Ordering}, time::{Duration, Instant}};

const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_NODES: usize = 100_000;
fn malformed() -> Error { Error(415, "不是受支持的 Java 大端 NBT，或数据已损坏") }
fn budget() -> Error { Error(413, "NBT 深度、节点或大小超过预览预算") }

pub(super) fn check(cancel: &AtomicBool, started: Instant) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { return Err(Error(499, "NBT 读取已取消")); }
    if started.elapsed() >= Duration::from_secs(3) { return Err(Error(408, "NBT 解析超时")); }
    Ok(())
}
#[derive(Debug)]
enum Name { Encoded(Range<usize>), Index(usize) }
#[derive(Debug)]
struct Node {
    kind: u8,
    name: Name,
    body: Range<usize>,
    children: Vec<usize>,
    array_count: usize,
}
impl Node {
    fn count(&self) -> usize {
        match self.kind { 7 | 11 | 12 => self.array_count, 9 | 10 => self.children.len(), _ => 0 }
    }
}
pub struct Document { bytes: Vec<u8>, nodes: Vec<Node> }
impl Document {
    pub fn parse(bytes: Vec<u8>, cancel: &AtomicBool, started: Instant) -> Result<Self> {
        check(cancel, started)?;
        if bytes.len() > MAX_BYTES { return Err(budget()); }
        let nodes = {
            let mut p = Parser { bytes: &bytes, position: 0, nodes: Vec::new(), cancel, started };
            if p.byte()? != 10 { return Err(malformed()); }
            let name = Name::Encoded(p.string()?);
            let root = p.node(10, name, 1)?;
            if root != 0 || p.position != bytes.len() { return Err(malformed()); }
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
        for i in offset..end {
            check(cancel, started)?;
            if matches!(n.kind, 7 | 11 | 12) {
                let (kind, width) = match n.kind { 7 => (1, 1), 11 => (3, 4), _ => (4, 8) };
                let start = n.body.start + i * width;
                children.push(json!({"id":null,"name":format!("[{i}]"),"name_truncated":false,
                    "tag":tag_name(kind),"value":number(kind, &self.bytes[start..start+width])?,
                    "value_truncated":false,"count":0}));
            } else {
                children.push(self.view(n.children[i])?);
            }
        }
        let value = json!({"node":self.view(id)?,"children":children,"offset":offset,"total":total,
            "next_offset":if end < total { Some(end) } else { None }});
        check(cancel, started)?;
        Ok(value)
    }
    fn view(&self, id: usize) -> Result<Value> {
        let n = &self.nodes[id];
        let (name, name_truncated) = match &n.name {
            Name::Encoded(r) => display(&self.bytes[r.clone()], 128)?,
            Name::Index(i) => (format!("[{i}]"), false),
        };
        let (value, value_truncated) = match n.kind {
            1..=6 => (Some(number(n.kind, &self.bytes[n.body.clone()])?), false),
            8 => { let (s, truncated) = display(&self.bytes[n.body.clone()], 256)?; (Some(s), truncated) }
            _ => (None, false),
        };
        Ok(json!({"id":id,"name":name,"name_truncated":name_truncated,"tag":tag_name(n.kind),
            "value":value,"value_truncated":value_truncated,"count":n.count()}))
    }
    /// Allocation capacities; allocator metadata and temporary JSON are not included.
    pub fn memory_bytes(&self) -> usize {
        size_of::<Self>() + self.bytes.capacity() + self.nodes.capacity() * size_of::<Node>()
            + self.nodes.iter().map(|n| n.children.capacity() * size_of::<usize>()).sum::<usize>()
    }
    /// Only exact, unique Int tags; neither duplicate keys nor MC version are guessed.
    pub fn data_version(&self) -> Option<String> {
        fn named<'a>(doc: &'a Document, parent: &'a Node, name: &[u8]) -> Option<&'a Node> {
            let mut matches = parent.children.iter().map(|i| &doc.nodes[*i]).filter(|n|
                matches!(&n.name, Name::Encoded(r) if &doc.bytes[r.clone()] == name));
            let n = matches.next()?;
            if matches.next().is_some() { None } else { Some(n) }
        }
        let root = self.nodes.first()?;
        let has_root_version = root.children.iter().any(|i|
            matches!(&self.nodes[*i].name, Name::Encoded(r) if &self.bytes[r.clone()] == b"DataVersion"));
        let n = if has_root_version { named(self, root, b"DataVersion")? } else {
            let data = named(self, root, b"Data")?;
            if data.kind != 10 { return None; }
            named(self, data, b"DataVersion")?
        };
        if n.kind != 3 { return None; }
        number(3, &self.bytes[n.body.clone()]).ok()
    }
}
struct Parser<'a> {
    bytes: &'a [u8], position: usize, nodes: Vec<Node>, cancel: &'a AtomicBool, started: Instant,
}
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
    fn node(&mut self, kind: u8, name: Name, depth: usize) -> Result<usize> {
        check(self.cancel, self.started)?;
        if !(1..=12).contains(&kind) { return Err(malformed()); }
        if depth > MAX_DEPTH || self.nodes.len() >= MAX_NODES { return Err(budget()); }
        let id = self.nodes.len();
        self.nodes.push(Node { kind, name, body: self.position..self.position, children: Vec::new(), array_count: 0 });
        match kind {
            1..=6 => {
                let width = match kind { 1 => 1, 2 => 2, 3 | 5 => 4, _ => 8 };
                self.nodes[id].body = self.take(width)?;
            }
            7 | 11 | 12 => {
                let count = self.length()?;
                let width = match kind { 7 => 1, 11 => 4, _ => 8 };
                self.nodes[id].body = self.take(count.checked_mul(width).ok_or_else(malformed)?)?;
                self.nodes[id].array_count = count;
            }
            8 => self.nodes[id].body = self.string()?,
            9 => {
                let element = self.byte()?;
                let count = self.length()?;
                if element > 12 || (element == 0 && count != 0) { return Err(malformed()); }
                if count > MAX_NODES - self.nodes.len() { return Err(budget()); }
                let minimum: usize = match element { 0 => 0, 1 | 10 => 1, 2 | 8 => 2, 9 => 5, 4 | 6 => 8, _ => 4 };
                if count.checked_mul(minimum).ok_or_else(malformed)? > self.bytes.len() - self.position {
                    return Err(malformed());
                }
                self.nodes[id].children.try_reserve_exact(count).map_err(|_| budget())?;
                for i in 0..count {
                    let child = self.node(element, Name::Index(i), depth + 1)?;
                    self.nodes[id].children.push(child);
                }
            }
            10 => loop {
                check(self.cancel, self.started)?;
                let child_kind = self.byte()?;
                if child_kind == 0 { break; }
                if child_kind > 12 { return Err(malformed()); }
                let name = Name::Encoded(self.string()?);
                let child = self.node(child_kind, name, depth + 1)?;
                self.nodes[id].children.push(child);
            },
            _ => return Err(malformed()),
        }
        check(self.cancel, self.started)?;
        Ok(id)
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
