//! Read-only AML subset for control-method batteries. Unsupported operations
//! fail evaluation. Never execute arbitrary firmware I/O or scan method bodies
//! for apparent declarations.
use alloc::{collections::BTreeMap, vec::Vec};

type Seg = [u8; 4];
pub(super) type Path = Vec<Seg>;
type Bytes<'a> = &'a [u8];

fn byte(data: &mut Bytes) -> Option<u8> {
    let (b, rest) = data.split_first()?;
    *data = rest;
    Some(*b)
}
fn take<'a>(data: &mut Bytes<'a>, n: usize) -> Option<Bytes<'a>> {
    let (v, rest) = data.split_at_checked(n)?;
    *data = rest;
    Some(v)
}
fn length(data: &mut Bytes) -> Option<usize> {
    let lead = byte(data)?;
    let count = lead >> 6;
    if count == 0 {
        return Some(lead as usize);
    }
    let mut n = (lead & 15) as usize;
    for i in 0..count {
        n |= (byte(data)? as usize) << (4 + i * 8)
    }
    Some(n)
}
fn block<'a>(data: &mut Bytes<'a>) -> Option<Bytes<'a>> {
    let start = data.len();
    let size = length(data)?;
    take(data, size.checked_sub(start - data.len())?)
}
fn segment(data: &mut Bytes) -> Option<Seg> {
    let name: Seg = take(data, 4)?.try_into().ok()?;
    name.iter()
        .enumerate()
        .all(|(i, b)| *b == b'_' || b.is_ascii_uppercase() || (i > 0 && b.is_ascii_digit()))
        .then_some(name)
}
fn path(data: &mut Bytes, scope: &[Seg]) -> Option<Path> {
    let mut p = scope.to_vec();
    if data.first() == Some(&b'\\') {
        byte(data)?;
        p.clear()
    }
    while data.first() == Some(&b'^') {
        byte(data)?;
        p.pop()?;
    }
    let n = match *data.first()? {
        0 => {
            byte(data)?;
            0
        }
        0x2e => {
            byte(data)?;
            2
        }
        0x2f => {
            byte(data)?;
            byte(data)? as usize
        }
        _ => 1,
    };
    if p.len() + n > 32 {
        return None;
    }
    for _ in 0..n {
        p.push(segment(data)?)
    }
    Some(p)
}
fn integer(data: &mut Bytes) -> Option<u64> {
    let n = match byte(data)? {
        0 => return Some(0),
        1 => return Some(1),
        255 => return Some(u64::MAX),
        0x0a => 1,
        0x0b => 2,
        0x0c => 4,
        0x0e => 8,
        _ => return None,
    };
    let mut bytes = [0; 8];
    bytes[..n].copy_from_slice(take(data, n)?);
    Some(u64::from_le_bytes(bytes))
}
fn string<'a>(data: &mut Bytes<'a>) -> Option<Bytes<'a>> {
    let n = data.iter().position(|b| *b == 0)?;
    Some(&take(data, n + 1)?[..n])
}

enum Entry<'a> {
    Mutex,
    Data(Bytes<'a>),
    Method(Bytes<'a>, usize),
    Region(usize, usize),
    Memory(usize, usize),
    Field(Path, usize, usize),
}
#[derive(Default)]
pub(super) struct Namespace<'a> {
    pub trace: Option<fn(&[Seg], &[u8])>,
    entries: BTreeMap<Path, Entry<'a>>,
    devices: Vec<Path>,
    connected: BTreeMap<Path, Value<'a>>,
}
impl<'a> Namespace<'a> {
    pub fn load_table(&mut self, data: Bytes<'a>) -> Option<()> {
        self.load(data, &[], 0)
    }
    fn load(&mut self, mut data: Bytes<'a>, scope: &[Seg], depth: u8) -> Option<()> {
        if depth >= 24 {
            return None;
        }
        while !data.is_empty() {
            let op = match byte(&mut data)? {
                0x5b => 0x5b00 | u16::from(byte(&mut data)?),
                v => u16::from(v),
            };
            match op {
                0x10 | 0x5b82..=0x5b85 => {
                    let mut body = block(&mut data)?;
                    let p = path(&mut body, scope)?;
                    if op == 0x5b82 {
                        self.devices.push(p.clone())
                    }
                    if op == 0x5b83 {
                        take(&mut body, 6)?;
                    }
                    if op == 0x5b84 {
                        take(&mut body, 3)?;
                    }
                    // The enclosing package gives a safe boundary for recovery.
                    if self.load(body, &p, depth + 1).is_none()
                        && let Some(trace) = self.trace
                    {
                        trace(&p, body);
                    }
                }
                0x14 => {
                    let mut body = block(&mut data)?;
                    let p = path(&mut body, scope)?;
                    let args = byte(&mut body)? & 7;
                    self.entries.insert(p, Entry::Method(body, args as usize));
                }
                8 => {
                    let p = path(&mut data, scope)?;
                    let start = data;
                    match *data.first()? {
                        0x11..=0x13 => {
                            byte(&mut data)?;
                            block(&mut data)?;
                        }
                        0x0d => {
                            byte(&mut data)?;
                            string(&mut data)?;
                        }
                        0 | 1 | 0xff | 0x0a..=0x0c | 0x0e => {
                            integer(&mut data)?;
                        }
                        _ => {
                            path(&mut data, scope)?;
                        }
                    }
                    self.entries
                        .insert(p, Entry::Data(&start[..start.len() - data.len()]));
                }
                0x5b80 => {
                    let p = path(&mut data, scope)?;
                    let space = byte(&mut data)?;
                    // PCI and memory regions often use named addresses. Consume
                    // both operands even when we don't support the region.
                    let base = self.region_operand(&mut data, scope)?;
                    let len = self.region_operand(&mut data, scope)?;
                    if space == 3
                        && let (Some(base), Some(len)) = (base, len)
                        && base.checked_add(len)? <= 256
                    {
                        self.entries.insert(p, Entry::Region(base, len));
                    } else if space == 0
                        && let (Some(base), Some(len)) = (base, len)
                    {
                        self.entries.insert(p, Entry::Memory(base, len));
                    }
                }
                0x5b81 => {
                    let _ = self.fields(block(&mut data)?, scope);
                }
                0x5b86 | 0x5b87 | 0xa0 | 0xa1 | 0xa2 => {
                    block(&mut data)?;
                }
                0x5b01 => {
                    let p = path(&mut data, scope)?;
                    byte(&mut data)?;
                    self.entries.insert(p, Entry::Mutex);
                }
                0x5b02 | 0x15 => {
                    path(&mut data, scope)?;
                    take(
                        &mut data,
                        match op {
                            0x15 => 2,
                            _ => 0,
                        },
                    )?;
                }
                6 => {
                    path(&mut data, scope)?;
                    path(&mut data, scope)?;
                }
                0xa3 => {}
                _ => return None,
            }
        }
        Some(())
    }
    fn region_operand(&self, data: &mut Bytes, scope: &[Seg]) -> Option<Option<usize>> {
        self.region_term(data, scope, 0)
    }
    fn region_term(&self, data: &mut Bytes, scope: &[Seg], depth: u8) -> Option<Option<usize>> {
        if depth >= 12 {
            return None;
        }
        if data.first() == Some(&0x72) {
            byte(data)?;
            let a = self.region_term(data, scope, depth + 1)?;
            let b = self.region_term(data, scope, depth + 1)?;
            if byte(data)? != 0 {
                return None;
            }
            return Some(a.zip(b).and_then(|(a, b)| a.checked_add(b)));
        }
        if matches!(data.first()?, 0 | 1 | 255 | 0x0a..=0x0c | 0x0e) {
            return Some(Some(integer(data)? as usize));
        }
        let p = self.reference(data, scope)?;
        Some(match self.entries.get(&p) {
            Some(Entry::Data(bytes)) => integer(&mut &bytes[..]).map(|v| v as usize),
            _ => None,
        })
    }
    fn fields(&mut self, mut body: Bytes, scope: &[Seg]) -> Option<()> {
        let region = self.reference(&mut body, scope)?;
        if !matches!(
            self.entries.get(&region),
            Some(Entry::Region(..) | Entry::Memory(..))
        ) {
            return None;
        }
        byte(&mut body)?;
        let mut bit = 0usize;
        while !body.is_empty() {
            match body[0] {
                0 => {
                    byte(&mut body)?;
                    bit = bit.checked_add(length(&mut body)?)?;
                }
                1 => {
                    take(&mut body, 3)?;
                }
                3 => {
                    take(&mut body, 4)?;
                }
                _ => {
                    let mut p = scope.to_vec();
                    p.push(segment(&mut body)?);
                    let size = length(&mut body)?;
                    self.entries
                        .insert(p, Entry::Field(region.clone(), bit, size));
                    bit = bit.checked_add(size)?;
                }
            }
        }
        Some(())
    }
    fn reference(&self, data: &mut Bytes, scope: &[Seg]) -> Option<Path> {
        let search = matches!(data.first()?, b'_' | b'A'..=b'Z');
        let mut p = path(data, scope)?;
        if search {
            while p.len() > 1 && !self.entries.contains_key(&p) {
                p.remove(p.len() - 2);
            }
        }
        Some(p)
    }
    pub fn memory_field(&self, scope: &[Seg], name: Seg) -> Option<(usize, usize, usize, usize)> {
        let mut p = scope.to_vec();
        p.push(name);
        let Entry::Field(region, bit, width) = self.entries.get(&p)? else {
            return None;
        };
        let Entry::Memory(base, len) = self.entries.get(region)? else {
            return None;
        };
        if bit.checked_add(*width)? > len.checked_mul(8)? {
            return None;
        }
        Some((*base, *len, *bit, *width))
    }

    pub fn method(&self, scope: &[Seg], name: Seg) -> Option<&[u8]> {
        let mut p = scope.to_vec();
        p.push(name);
        let Entry::Method(body, _) = self.entries.get(&p)? else {
            return None;
        };
        Some(body)
    }

    pub fn has(&self, device: &Path, name: Seg) -> bool {
        let mut p = device.clone();
        p.push(name);
        self.entries.contains_key(&p)
    }
    // _REG(EmbeddedControl, Connect) commonly records Arg1 in a named
    // integer checked by _STA and _BST. Commit only completed evaluations.
    pub fn connect_ec(&mut self, device: &Path, read: &dyn Fn(u8) -> Option<u8>) -> Option<()> {
        let mut p = device.clone();
        p.push(*b"_REG");
        let Some(entry) = self.entries.get(&p) else {
            return Some(());
        };
        let Entry::Method(body, 2) = entry else {
            return None;
        };
        let mut vars = Slots::new();
        vars.insert(0x68, Value::Number(3));
        vars.insert(0x69, Value::Number(1));
        let mut eval = Eval {
            ns: self,
            read,
            budget: 512,
            packages: BTreeMap::new(),
        };
        eval.run(body, device, &mut vars, 0)?;
        self.connected = eval.packages;
        Some(())
    }
    pub fn devices(&self, id: u64, text: &[u8]) -> Vec<Path> {
        self.devices
            .iter()
            .filter(|d| match self.get(d, *b"_HID", &|_| None) {
                Some(Value::Number(n)) => n == id,
                Some(Value::Bytes(s)) => s == text,
                _ => false,
            })
            .cloned()
            .collect()
    }
    pub fn get(
        &self,
        device: &Path,
        name: Seg,
        read: &dyn Fn(u8) -> Option<u8>,
    ) -> Option<Value<'a>> {
        let mut p = device.clone();
        p.push(name);
        Eval {
            ns: self,
            read,
            budget: 512,
            packages: BTreeMap::new(),
        }
        .named(&p, &[], 0)
    }
}

#[derive(Clone)]
pub(super) enum Value<'a> {
    Number(u64),
    Bytes(Bytes<'a>),
    Package(Vec<Option<u64>>),
}
impl Value<'_> {
    pub fn number(&self) -> Option<u64> {
        if let Self::Number(n) = self {
            Some(*n)
        } else {
            None
        }
    }
    pub fn field(&self, index: usize) -> Option<u64> {
        let Self::Package(v) = self else { return None };
        v.get(index)?.filter(|n| *n < u32::MAX as u64)
    }
}

struct Eval<'a, 'b> {
    ns: &'b Namespace<'a>,
    read: &'b dyn Fn(u8) -> Option<u8>,
    budget: usize,
    // Store(Index(...)) updates are private to the current evaluation.
    packages: BTreeMap<Path, Value<'a>>,
}
type Slots<'a> = BTreeMap<u8, Value<'a>>;
impl<'a> Eval<'a, '_> {
    fn named(&mut self, p: &Path, args: &[Value<'a>], depth: u8) -> Option<Value<'a>> {
        let result = self.evaluate(p, args, depth);
        if result.is_none()
            && let Some(trace) = self.ns.trace
        {
            let bytes = match self.ns.entries.get(p) {
                Some(Entry::Method(body, _) | Entry::Data(body)) => *body,
                _ => &[],
            };
            trace(p, bytes);
        }
        result
    }

    fn evaluate(&mut self, p: &Path, args: &[Value<'a>], depth: u8) -> Option<Value<'a>> {
        if depth > 16 {
            return None;
        }
        if let Some(value) = self.packages.get(p).or_else(|| self.ns.connected.get(p)) {
            return Some(value.clone());
        }
        let scope = p.get(..p.len().checked_sub(1)?)?;
        let mut vars = Slots::new();
        match self.ns.entries.get(p)? {
            Entry::Data(data) => self.expr(&mut &data[..], scope, &mut vars, depth + 1),
            Entry::Method(body, count) if *count == args.len() => {
                for (i, v) in args.iter().enumerate() {
                    vars.insert(0x68 + i as u8, v.clone());
                }
                self.run(body, scope, &mut vars, depth + 1)?
            }
            Entry::Field(region, bit, size) => {
                let Entry::Region(base, len) = self.ns.entries.get(region)? else {
                    return None;
                };
                if *size == 0 || *size > 64 || bit.checked_add(*size)? > len * 8 {
                    return None;
                }
                let mut value = 0u128;
                for (i, offset) in (bit / 8..(bit + size).div_ceil(8)).enumerate() {
                    value |= u128::from((self.read)((base + offset) as u8)?) << (8 * i);
                }
                Some(Value::Number(
                    ((value >> (bit % 8)) & ((1u128 << size) - 1)) as u64,
                ))
            }
            Entry::Memory(..) => None,
            _ => None,
        }
    }
    fn run(
        &mut self,
        mut data: Bytes<'a>,
        scope: &[Seg],
        vars: &mut Slots<'a>,
        depth: u8,
    ) -> Option<Option<Value<'a>>> {
        if depth > 16 {
            return None;
        }
        while !data.is_empty() {
            self.budget = self.budget.checked_sub(1)?;
            match data[0] {
                0xa4 => {
                    byte(&mut data)?;
                    return Some(Some(self.expr(&mut data, scope, vars, depth + 1)?));
                }
                0xa0 => {
                    byte(&mut data)?;
                    let mut body = block(&mut data)?;
                    let yes = self.expr(&mut body, scope, vars, depth + 1)?.number()? != 0;
                    let other = if data.first() == Some(&0xa1) {
                        byte(&mut data)?;
                        block(&mut data)?
                    } else {
                        &[]
                    };
                    if let Some(value) =
                        self.run(if yes { body } else { other }, scope, vars, depth + 1)?
                    {
                        return Some(Some(value));
                    }
                }
                0xa3 => {
                    byte(&mut data)?;
                }
                _ => {
                    self.expr(&mut data, scope, vars, depth + 1)?;
                }
            }
        }
        Some(None)
    }
    fn expr(
        &mut self,
        data: &mut Bytes<'a>,
        scope: &[Seg],
        vars: &mut Slots<'a>,
        depth: u8,
    ) -> Option<Value<'a>> {
        if depth > 16 {
            return None;
        }
        self.budget = self.budget.checked_sub(1)?;
        let op = *data.first()?;
        match op {
            0 | 1 | 255 | 0x0a..=0x0c | 0x0e => Some(Value::Number(integer(data)?)),
            0x0d => {
                byte(data)?;
                Some(Value::Bytes(string(data)?))
            }
            0x11 => {
                byte(data)?;
                let mut body = block(data)?;
                let n = integer(&mut body)? as usize;
                Some(Value::Bytes(take(&mut body, n)?))
            }
            0x12 | 0x13 => {
                byte(data)?;
                let mut body = block(data)?;
                let n = if op == 0x12 {
                    byte(&mut body)? as usize
                } else {
                    integer(&mut body)? as usize
                };
                if n > 64 {
                    return None;
                }
                let mut values = Vec::new();
                for _ in 0..n {
                    if body.is_empty() {
                        break;
                    }
                    values.push(self.expr(&mut body, scope, vars, depth + 1)?.number());
                }
                values.resize(n, None);
                Some(Value::Package(values))
            }
            0x60..=0x6e => vars.get(&byte(data)?).cloned(),
            0x5b => {
                byte(data)?;
                let op = byte(data)?;
                // READER serializes all AML execution. Only namespace-local
                // mutexes are covered by it, never the firmware global lock.
                let mutex = self.ns.reference(data, scope)?;
                if !matches!(self.ns.entries.get(&mutex), Some(Entry::Mutex)) {
                    return None;
                }
                match op {
                    0x23 => {
                        take(data, 2)?;
                    }
                    0x27 => {}
                    _ => return None,
                }
                Some(Value::Number(0))
            }
            0x83 => {
                byte(data)?;
                if byte(data)? != 0x88 {
                    return None;
                }
                let object = self.expr(data, scope, vars, depth + 1)?;
                let i = self.expr(data, scope, vars, depth + 1)?.number()? as usize;
                if byte(data)? != 0 {
                    return None;
                }
                let n = match object {
                    Value::Bytes(bytes) => u64::from(*bytes.get(i)?),
                    Value::Package(items) => (*items.get(i)?)?,
                    _ => return None,
                };
                Some(Value::Number(n))
            }
            0x70 => {
                byte(data)?;
                let value = self.expr(data, scope, vars, depth + 1)?;
                self.store(data, scope, vars, depth, value.clone())?;
                Some(value)
            }
            0x72 | 0x74 | 0x77 | 0x79 | 0x7a | 0x7b | 0x7d | 0x7f | 0x90..=0x95 => {
                byte(data)?;
                let a = self.expr(data, scope, vars, depth + 1)?.number()?;
                if op == 0x92 {
                    return Some(Value::Number((a == 0) as u64));
                }
                let b = self.expr(data, scope, vars, depth + 1)?.number()?;
                let result = Value::Number(match op {
                    0x72 => a.wrapping_add(b),
                    0x74 => a.wrapping_sub(b),
                    0x77 => a.wrapping_mul(b),
                    0x79 => {
                        if b < 64 {
                            a << b
                        } else {
                            0
                        }
                    }
                    0x7a => {
                        if b < 64 {
                            a >> b
                        } else {
                            0
                        }
                    }
                    0x7b => a & b,
                    0x7d => a | b,
                    0x7f => a ^ b,
                    0x90 => (a != 0 && b != 0) as u64,
                    0x91 => (a != 0 || b != 0) as u64,
                    0x93 => (a == b) as u64,
                    0x94 => (a > b) as u64,
                    _ => (a < b) as u64,
                });
                if op < 0x90 {
                    self.store(data, scope, vars, depth, result.clone())?
                }
                Some(result)
            }
            _ => {
                let p = self.ns.reference(data, scope)?;
                let mut args = Vec::new();
                if let Entry::Method(_, count) = self.ns.entries.get(&p)? {
                    for _ in 0..*count {
                        args.push(self.expr(data, scope, vars, depth + 1)?)
                    }
                }
                self.named(&p, &args, depth + 1)
            }
        }
    }
    fn store(
        &mut self,
        data: &mut Bytes<'a>,
        scope: &[Seg],
        vars: &mut Slots<'a>,
        depth: u8,
        value: Value<'a>,
    ) -> Option<()> {
        if matches!(
            data.first()?,
            b'A'..=b'Z' | b'_' | 0x5c | 0x5e | 0x2e | 0x2f
        ) {
            let p = self.ns.reference(data, scope)?;
            if !matches!(self.ns.entries.get(&p), Some(Entry::Data(_))) {
                return None;
            }
            self.packages.insert(p, value);
            return Some(());
        }
        match byte(data)? {
            0 => {}
            slot @ 0x60..=0x6e => {
                vars.insert(slot, value);
            }
            0x88 => {
                enum Target {
                    Slot(u8),
                    Named(Path),
                }
                let target = if matches!(data.first()?, 0x60..=0x6e) {
                    Target::Slot(byte(data)?)
                } else {
                    let p = self.ns.reference(data, scope)?;
                    if !matches!(self.ns.entries.get(&p), Some(Entry::Data(_))) {
                        return None;
                    }
                    if !self.packages.contains_key(&p) {
                        let initial = self.named(&p, &[], depth + 1)?;
                        self.packages.insert(p.clone(), initial);
                    }
                    Target::Named(p)
                };
                let i = self.expr(data, scope, vars, depth + 1)?.number()? as usize;
                if byte(data)? != 0 {
                    return None;
                }
                let package = match target {
                    Target::Slot(slot) => vars.get_mut(&slot)?,
                    Target::Named(p) => self.packages.get_mut(&p)?,
                };
                let Value::Package(items) = package else {
                    return None;
                };
                *items.get_mut(i)? = Some(value.number()?);
            }
            _ => return None,
        }
        Some(())
    }
}
