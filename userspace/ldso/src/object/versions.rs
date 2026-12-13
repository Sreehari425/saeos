//! Keep offsets into the object's checked string table, never self-references.
use super::*;
use saeos_elf::version::*;
impl ElfRecord for Verdef {}
impl ElfRecord for Verdaux {}
impl ElfRecord for Verneed {}
impl ElfRecord for Vernaux {}
impl ElfRecord for u16 {}

#[derive(Clone, Copy)]
pub struct Node {
    pub index: u16,
    pub hash: u32,
    pub name: u32,
    pub file: Option<u32>,
    pub weak: bool,
}
#[derive(Default)]
pub struct Metadata {
    pub nodes: Vec<Node>,
    pub(super) symbols: usize,
    pub(super) strings: usize,
    pub(super) bytes: usize,
    versym: usize,
    pub(super) count: usize,
    pub hash: HashTable,
}
#[derive(Default)]
pub struct HashTable {
    pub gnu: bool,
    pub buckets: usize,
    pub chains: usize,
    pub count: u32,
    pub first: u32,
    pub bloom: usize,
    pub words: u32,
    pub shift: u32,
}
const INVALID: &str = "invalid ELF symbol version metadata";
impl Object {
    pub(super) fn parse_metadata(&mut self) -> Result<()> {
        let g = self.tag(0x6ffffef5);
        let h = self.tag(4);
        let mut n = 0;
        if h != 0 {
            let [b, c] = self.item::<[u32; 2]>(h, 0)?;
            if b == 0 || c == 0 {
                return Err(BAD.into());
            }
            self.table::<u32>(h, 8 + 4 * (b as usize + c as usize))?;
            n = c as usize;
            self.meta.hash = HashTable {
                count: b,
                buckets: h + 8,
                chains: h + 8 + 4 * b as usize,
                ..Default::default()
            };
        }
        if g != 0 {
            let [b, first, words, shift] = self.item::<[u32; 4]>(g, 0)?;
            if b == 0 || !words.is_power_of_two() || shift >= 32 {
                return Err(BAD.into());
            }
            let bloom = g + 16;
            self.table::<usize>(bloom, words as usize * 8)?;
            let buckets = bloom + 8 * words as usize;
            let max = *self
                .table::<u32>(buckets, b as usize * 4)?
                .iter()
                .max()
                .ok_or(BAD)?;
            let chains = buckets + 4 * b as usize;
            if h == 0 {
                n = first as usize;
                if max != 0 {
                    let mut i = max.checked_sub(first).ok_or(BAD)? as usize;
                    loop {
                        let end = self.item::<u32>(chains, i)? & 1 != 0;
                        i += 1;
                        if i > 1 << 20 {
                            return Err(BAD.into());
                        }
                        if end {
                            break;
                        }
                    }
                    n += i;
                }
            }
            self.table::<u32>(chains, 4 * n.checked_sub(first as usize).ok_or(BAD)?)?;
            self.meta.hash = HashTable {
                gnu: true,
                count: b,
                buckets,
                chains,
                first,
                bloom,
                words,
                shift,
            };
        }
        if n == 0 || n > 1 << 20 {
            return Err("invalid symbol hash".into());
        }
        self.meta.symbols = self.tag(6);
        self.meta.strings = self.tag(5);
        self.meta.bytes = self.tag(10);
        self.meta.count = n;
        self.table::<Symbol>(self.meta.symbols, n * size_of::<Symbol>())?;
        self.table::<u8>(self.meta.strings, self.meta.bytes)?;
        self.meta.versym = self.tag(VERSYM);
        for tag in [VERSYM, VERDEF, VERDEFNUM, VERNEED, VERNEEDNUM] {
            if self.tags.iter().filter(|t| t[0] == tag).count() > 1 || self.tags.contains(&[tag, 0])
            {
                return Err(INVALID.into());
            }
        }
        let mut parents = Vec::new();
        for (tag, num) in [(VERDEF, VERDEFNUM), (VERNEED, VERNEEDNUM)] {
            let mut at = self.tag(tag);
            let count = self.tag(num);
            if (at == 0) != (count == 0) || count > 32767 || (count != 0 && self.meta.versym == 0) {
                return Err(INVALID.into());
            }
            for i in 0..count {
                if tag == VERDEF {
                    let d = self.item::<Verdef>(at, 0)?;
                    if d.revision != 1 || d.count == 0 || (d.flags & BASE != 0) != (d.index == 1) {
                        return Err(INVALID.into());
                    }
                    let mut aux = advance::<Verdef>(at, d.aux, true).ok_or(INVALID)?;
                    for j in 0..d.count {
                        let a = self.item::<Verdaux>(aux, 0)?;
                        if j == 0 {
                            self.add_node(Node {
                                index: d.index,
                                hash: d.hash,
                                name: a.name,
                                file: None,
                                weak: d.flags & WEAK != 0,
                            })?;
                        } else {
                            if parents.len() >= 32767 {
                                return Err(INVALID.into());
                            }
                            parents.push((d.index, a.name));
                        }
                        aux = advance::<Verdaux>(aux, a.next, j + 1 < d.count).ok_or(INVALID)?;
                    }
                    at = advance::<Verdef>(at, d.next, i + 1 < count).ok_or(INVALID)?;
                } else {
                    let d = self.item::<Verneed>(at, 0)?;
                    if d.revision != 1 || d.count == 0 || self.text(d.file as usize)?.is_empty() {
                        return Err(INVALID.into());
                    }
                    let mut aux = advance::<Verneed>(at, d.aux, true).ok_or(INVALID)?;
                    for j in 0..d.count {
                        let a = self.item::<Vernaux>(aux, 0)?;
                        self.add_node(Node {
                            index: a.index & !HIDDEN,
                            hash: a.hash,
                            name: a.name,
                            file: Some(d.file),
                            weak: a.flags & WEAK != 0,
                        })?;
                        aux = advance::<Vernaux>(aux, a.next, j + 1 < d.count).ok_or(INVALID)?;
                    }
                    at = advance::<Verneed>(at, d.next, i + 1 < count).ok_or(INVALID)?;
                }
            }
        }
        self.meta.nodes.sort_unstable_by_key(|v| v.index);
        if self.meta.nodes.windows(2).any(|w| w[0].index == w[1].index) {
            return Err(INVALID.into());
        }
        for (child, offset) in parents {
            let name = self.text(offset as usize)?;
            if !self.meta.nodes.iter().any(|v| {
                v.index != child && v.file.is_none() && self.text(v.name as usize) == Ok(name)
            }) {
                return Err(INVALID.into());
            }
        }
        if self.meta.versym != 0 {
            for &raw in self.table::<u16>(self.meta.versym, n * 2)? {
                if raw & HIDDEN != 0 && raw & !HIDDEN < 2 {
                    return Err(INVALID.into());
                }
                self.node(raw)?;
            }
        }
        Ok(())
    }
    fn add_node(&mut self, v: Node) -> Result<()> {
        let s = self.text(v.name as usize)?;
        if v.index == 0
            || v.index >= HIDDEN
            || (v.file.is_some() && v.index == 1)
            || s.is_empty()
            || saeos_elf::sysv_hash(s.as_bytes()) != v.hash
            || self.meta.nodes.len() >= 32767
        {
            return Err(INVALID.into());
        }
        self.meta.nodes.push(v);
        Ok(())
    }
    fn node(&self, raw: u16) -> Result<Option<&Node>> {
        let index = raw & !HIDDEN;
        if index < 2 {
            return Ok(None);
        }
        let pos = self
            .meta
            .nodes
            .binary_search_by_key(&index, |v| v.index)
            .map_err(|_| INVALID)?;
        Ok(Some(&self.meta.nodes[pos]))
    }
    pub fn version(&self, index: usize) -> Result<(u16, Option<&str>, Option<u32>)> {
        if index >= self.meta.count {
            return Err(BAD.into());
        }
        if self.meta.versym == 0 {
            return Ok((1, None, None));
        }
        let raw = self.item::<u16>(self.meta.versym, index)?;
        let node = self.node(raw)?;
        Ok((
            raw,
            node.map(|v| self.text(v.name as usize)).transpose()?,
            node.map(|v| v.hash),
        ))
    }
}
