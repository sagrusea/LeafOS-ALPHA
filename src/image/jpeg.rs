//! 8-bit grayscale and YCbCr JPEG. SOF0 streams directly into RGBX.
//! SOF2 retains quantized coefficients between scans.
use super::{Error::*, Image, Limits, Result};

mod progressive;

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (head, tail) = input.split_at_checked(n).ok_or(Invalid)?;
    *input = tail;
    Ok(head)
}

fn byte(input: &mut &[u8]) -> Result<u8> {
    Ok(take(input, 1)?[0])
}

fn word(input: &mut &[u8]) -> Result<usize> {
    let b = take(input, 2)?;
    Ok(usize::from(u16::from_be_bytes([b[0], b[1]])))
}

fn marker(input: &mut &[u8]) -> Result<u8> {
    if byte(input)? != 0xff {
        return Err(Invalid);
    }
    loop {
        match byte(input)? {
            0xff => continue,
            0 => return Err(Invalid),
            m => return Ok(m),
        }
    }
}

struct Bits<'a> {
    input: &'a [u8],
    buffer: u64,
    left: u8,
}

impl Bits<'_> {
    // Keep unread bits left-aligned. Bulk loading is safe only when the
    // entire word contains no FF (stuffing, restart, or end of scan).
    #[inline]
    fn refill(&mut self) {
        if let Some((bytes, rest)) = self.input.split_first_chunk::<4>() {
            let word = u32::from_be_bytes(*bytes);
            let x = !word;
            if x.wrapping_sub(0x01010101) & !x & 0x80808080 == 0 {
                self.buffer |= u64::from(word) << (32 - self.left);
                self.left += 32;
                self.input = rest;
                return;
            }
        }
        self.refill_tail();
    }

    #[inline(never)]
    fn refill_tail(&mut self) {
        while self.left < 24 {
            let Some((&b, rest)) = self.input.split_first() else {
                break;
            };
            if b == 0xff {
                let Some((&0, tail)) = rest.split_first() else {
                    break;
                };
                self.input = tail;
            } else {
                self.input = rest;
            }
            self.buffer |= u64::from(b) << (56 - self.left);
            self.left += 8;
        }
    }

    #[inline]
    fn advance(&mut self, n: u8) {
        self.buffer <<= n;
        self.left -= n;
    }

    #[inline]
    fn read(&mut self, n: u8) -> Result<u32> {
        if self.left < n {
            self.refill();
            if self.left < n {
                return Err(Invalid);
            }
        }
        let value = ((self.buffer >> 32) >> (32 - n)) as u32;
        self.advance(n);
        Ok(value)
    }

    fn signed(&mut self, n: u8) -> Result<i32> {
        if n == 0 {
            return Ok(0);
        }
        Ok(extend(self.read(n)? as i32, n))
    }

    fn align(&mut self) -> Result<()> {
        if self.left >= 8 || (!self.buffer).leading_zeros() < u32::from(self.left) {
            return Err(Invalid);
        }
        self.left = 0;
        self.buffer = 0;
        Ok(())
    }

    fn finish(&mut self, expected: u8) -> Result<()> {
        self.align()?;
        if marker(&mut self.input)? != expected {
            return Err(Invalid);
        }
        Ok(())
    }
}

fn extend(value: i32, n: u8) -> i32 {
    if 2 * value < 1 << n {
        value + 1 - (1 << n)
    } else {
        value
    }
}

#[derive(Clone, Copy)]
struct Huffman<'a> {
    end: [u32; 16],
    offset: [i32; 16],
    symbols: &'a [u8],
    prefix: [Prefix; 256],
}

// A sequential scan can consume the magnitude along with the Huffman
// code when both fit in the eight-bit prefix. Progressive scans only
// consume the code, since correction bits follow different rules.
#[derive(Clone, Copy, Default)]
struct Prefix {
    len: u8,
    symbol: u8,
    total: u8,
    value: i8,
}

impl Default for Huffman<'_> {
    fn default() -> Self {
        Self {
            end: [0; 16],
            offset: [0; 16],
            symbols: &[],
            prefix: [Prefix::default(); 256],
        }
    }
}

impl<'a> Huffman<'a> {
    fn parse(input: &mut &'a [u8], ac: bool) -> Result<Self> {
        let mut table = Self::default();
        let mut code = 0;
        let mut count = 0;
        let counts = take(input, 16)?;
        for (i, &n) in counts.iter().enumerate() {
            table.offset[i] = count as i32 - code as i32;
            count += usize::from(n);
            code += u32::from(n);
            // Oversubscribed trees and the reserved all-ones code are invalid.
            if code >= 1 << (i + 1) || count > 256 {
                return Err(Invalid);
            }
            table.end[i] = code;
            code <<= 1;
        }
        table.symbols = take(input, count)?;
        if count == 0
            || table
                .symbols
                .iter()
                .any(|&s| if ac { s & 15 > 10 } else { s > 11 })
        {
            return Err(Invalid);
        }
        let mut start = 0;
        let mut symbols = table.symbols.iter();
        for (i, &n) in counts[..8].iter().enumerate() {
            let span = 128 >> i;
            for &symbol in symbols.by_ref().take(usize::from(n)) {
                let end = start + span;
                let len = i as u8 + 1;
                let n = symbol & 15;
                let total = len + n;
                for (suffix, entry) in table
                    .prefix
                    .get_mut(start..end)
                    .ok_or(Invalid)?
                    .iter_mut()
                    .enumerate()
                {
                    entry.len = len;
                    entry.symbol = symbol;
                    if total <= 8 {
                        entry.total = total;
                        let magnitude = (suffix >> (8 - total)) as i32;
                        entry.value = extend(magnitude, n) as i8;
                    }
                }
                start = end;
            }
        }
        Ok(table)
    }

    #[inline]
    fn coefficient(&self, bits: &mut Bits<'_>) -> Result<(u8, i32)> {
        if bits.left < 8 {
            bits.refill();
        }
        let entry = self.prefix[(bits.buffer >> 56) as usize];
        if entry.total != 0 && entry.total <= bits.left {
            bits.advance(entry.total);
            return Ok((entry.symbol, i32::from(entry.value)));
        }
        self.long_coefficient(bits)
    }

    #[inline(never)]
    fn long_coefficient(&self, bits: &mut Bits<'_>) -> Result<(u8, i32)> {
        let symbol = self.symbol(bits)?;
        Ok((symbol, bits.signed(symbol & 15)?))
    }

    // Group complete AC symbols for reduced sequential scans. The low
    // four signed amplitudes occupy separate 16-bit lanes. A 2x2 IDCT
    // needs positions 1, 2 and 4, possibly spanning multiple runs.
    fn prepare_skip(&self, skip: &mut SkipTable) -> Result<()> {
        if self.symbols.is_empty() {
            return Ok(());
        }
        skip.try_reserve_exact(1 << LOOKAHEAD)
            .map_err(|_| NoMemory)?;
        for key in 0..1usize << LOOKAHEAD {
            let mut entry = Run::default();
            let mut advance = 0;
            while entry.bits < LOOKAHEAD && advance < 64 {
                let left = LOOKAHEAD - entry.bits;
                let prefix = ((key << entry.bits) >> (LOOKAHEAD - 8)) & 255;
                let p = self.prefix[prefix];
                let n = p.symbol & 15;
                if p.len == 0 || p.len + n > left {
                    break;
                }
                entry.bits += p.len + n;
                if p.symbol == 0 {
                    entry.end = true;
                    break;
                }
                advance += 1 + (p.symbol >> 4);
                if advance <= 4 {
                    let magnitude = (key >> (LOOKAHEAD - entry.bits)) & ((1 << n) - 1);
                    entry.ac |= (extend(magnitude as i32, n) as u16 as u64) << (16 * (advance - 1));
                }
            }
            entry.advance = advance;
            skip.push(entry);
        }
        Ok(())
    }

    // Consume every remaining amplitude even if the reduced IDCT discards
    // its frequency. Close to the end of a block, avoid eating a code
    // from the next block if a run fills position 63 without an EOB.
    #[inline]
    fn reduced_ac<const N: usize>(
        &self,
        mut k: usize,
        bits: &mut Bits<'_>,
        skip: &SkipTable,
    ) -> Result<u64> {
        let mut values = 0;
        while k < 64 {
            let entry = bits.run(skip);
            let next = k + usize::from(entry.advance);
            if entry.bits != 0 && entry.bits <= bits.left && next < 64 {
                bits.advance(entry.bits);
                if N == 2 && k <= 4 {
                    values |= entry.ac << (16 * (k - 1));
                }
                if entry.end {
                    break;
                }
                k = next;
            } else {
                let (symbol, value) = self.long_coefficient(bits)?;
                if symbol == 0 {
                    break;
                }
                k += usize::from(symbol >> 4) + 1;
                if N == 2 && k <= 5 {
                    values |= (value as u16 as u64) << (16 * (k - 2));
                }
            }
        }
        if k > 64 {
            return Err(Invalid);
        }
        Ok(values)
    }

    #[inline]
    fn symbol(&self, bits: &mut Bits<'_>) -> Result<u8> {
        if bits.left < 16 {
            bits.refill();
        }
        let Prefix { len, symbol, .. } = self.prefix[(bits.buffer >> 56) as usize];
        if len != 0 && len <= bits.left {
            bits.advance(len);
            return Ok(symbol);
        }
        self.long_symbol(bits)
    }

    #[inline(never)]
    fn long_symbol(&self, bits: &mut Bits<'_>) -> Result<u8> {
        for i in 8..usize::from(bits.left.min(16)) {
            let code = (bits.buffer >> (63 - i)) as u32;
            if code < self.end[i] {
                let index = code as i32 + self.offset[i];
                bits.advance(i as u8 + 1);
                return self.symbols.get(index as usize).copied().ok_or(Invalid);
            }
        }
        Err(Invalid)
    }
}

#[derive(Default, Clone, Copy)]
struct Component {
    id: u8,
    quant: usize,
    dc: usize,
    ac: usize,
    predictor: i32,
}

#[derive(Clone, Copy)]
struct Block<const N: usize> {
    samples: [[u8; N]; N],
    constant: bool,
}

impl<const N: usize> Block<N> {
    const EMPTY: Self = Self {
        samples: [[0; N]; N],
        constant: true,
    };
}

const LOOKAHEAD: u8 = 11;
#[derive(Clone, Copy, Default)]
struct Run {
    bits: u8,
    advance: u8,
    end: bool,
    ac: u64,
}

type SkipTable = alloc::vec::Vec<Run>;

impl Bits<'_> {
    #[inline]
    fn run(&mut self, table: &SkipTable) -> Run {
        if self.left < LOOKAHEAD {
            self.refill();
        }
        table[(self.buffer >> (64 - LOOKAHEAD)) as usize]
    }
}

#[derive(Default)]
struct Decoder<'a> {
    quant: [Option<&'a [u8]>; 4],
    dc: [Huffman<'a>; 4],
    ac: [Huffman<'a>; 4],
    components: [Component; 3],
    count: usize,
    width: usize,
    height: usize,
    hs: usize,
    vs: usize,
    restart: usize,
}

pub(super) fn decode(input: &[u8], limits: Limits, w: usize, h: usize) -> Result<Image> {
    let mut image = None;
    decode_into(input, limits, w, h, &mut image)?;
    image.ok_or(Invalid)
}

// Video uses a full-resolution, single-scan decode. No coefficient planes
// or reduced-resolution skip tables are needed. Reuse the RGBX staging
// buffer even if a damaged scan failed partway through writing it.
pub fn decode_frame(bytes: &[u8], image: &mut Option<Image>) -> Result<()> {
    let limits = Limits {
        max_file: 4 * 1024 * 1024,
        max_width: 1920,
        max_height: 1080,
        pixels: 1920 * 1080,
        coefficients: 0,
    };
    if bytes.len() > limits.max_file {
        return Err(TooLarge);
    }
    let input = bytes.strip_prefix(&[0xff, 0xd8]).ok_or(Invalid)?;
    decode_into(input, limits, usize::MAX, usize::MAX, image)
}

fn decode_into(
    mut input: &[u8],
    limits: Limits,
    w: usize,
    h: usize,
    image: &mut Option<Image>,
) -> Result<()> {
    let mut dec = Decoder::default();
    let mut scans = None;
    loop {
        let tag = marker(&mut input)?;
        if tag == 0xd9 {
            let frame: progressive::Frame = scans.ok_or(Invalid)?;
            *image = Some(match dec.block_size(w, h) {
                1 => frame.render::<1>(&dec),
                2 => frame.render::<2>(&dec),
                4 => frame.render::<4>(&dec),
                _ => frame.render::<8>(&dec),
            }?);
            return Ok(());
        }
        let len = word(&mut input)?.checked_sub(2).ok_or(Invalid)?;
        let mut body = take(&mut input, len)?;
        match tag {
            0xc0 | 0xc2 if dec.count == 0 => {
                dec.frame(&mut body)?;
                limits.check(dec.width, dec.height)?;
                if tag == 0xc2 {
                    if limits.coefficients == 0 {
                        return Err(Unsupported);
                    }
                    scans = Some(progressive::Frame::new(&dec, limits)?);
                }
            }
            0xdb if len > 0 => {
                while !body.is_empty() {
                    let index = usize::from(byte(&mut body)?);
                    let q = take(&mut body, 64)?;
                    if q.contains(&0) {
                        return Err(Invalid);
                    }
                    *dec.quant.get_mut(index).ok_or(Unsupported)? = Some(q);
                }
            }
            0xc4 if len > 0 => {
                while !body.is_empty() {
                    let id = byte(&mut body)?;
                    let tables = match id >> 4 {
                        0 => &mut dec.dc,
                        1 => &mut dec.ac,
                        _ => return Err(Invalid),
                    };
                    *tables.get_mut(usize::from(id & 15)).ok_or(Unsupported)? =
                        Huffman::parse(&mut body, id >= 16)?;
                }
            }
            0xdd => dec.restart = word(&mut body)?,
            0xda if dec.count != 0 => {
                if let Some(frame) = &mut scans {
                    frame.scan(&dec, body, &mut input)?;
                    continue;
                }
                return match dec.block_size(w, h) {
                    1 => dec.scan::<1>(body, input, image),
                    2 => dec.scan::<2>(body, input, image),
                    4 => dec.scan::<4>(body, input, image),
                    _ => dec.scan::<8>(body, input, image),
                };
            }
            0xee if body.starts_with(b"Adobe") && body.get(11) != Some(&1) => {
                return Err(Unsupported);
            }
            0xe0..=0xef | 0xfe => continue,
            _ => return Err(Unsupported),
        }
        if !body.is_empty() {
            return Err(Invalid);
        }
    }
}

impl Decoder<'_> {
    fn block_size(&self, w: usize, h: usize) -> usize {
        // The larger shrink ratio is the limiting axis for an aspect fit.
        match (self.width / w).max(self.height / h) {
            8.. => 1,
            4.. => 2,
            2.. => 4,
            _ => 8,
        }
    }

    fn frame(&mut self, body: &mut &[u8]) -> Result<()> {
        if byte(body)? != 8 {
            return Err(Unsupported);
        }
        self.height = word(body)?;
        self.width = word(body)?;
        self.count = usize::from(byte(body)?);
        if !matches!(self.count, 1 | 3) {
            return Err(Unsupported);
        }
        for i in 0..self.count {
            let id = byte(body)?;
            let sampling = byte(body)?;
            let quant = usize::from(byte(body)?);
            if self.components[..i].iter().any(|c| c.id == id) || quant >= 4 {
                return Err(Invalid);
            }
            self.components[i].id = id;
            self.components[i].quant = quant;
            if i == 0 {
                self.hs = usize::from(sampling >> 4);
                self.vs = usize::from(sampling & 15);
                if !(1..=2).contains(&self.hs) || !(1..=2).contains(&self.vs) {
                    return Err(Unsupported);
                }
                if self.count == 1 {
                    (self.hs, self.vs) = (1, 1);
                }
            } else if sampling != 0x11 {
                return Err(Unsupported);
            }
        }
        if self.count == 3 && self.components.map(|c| c.id) == *b"RGB" {
            return Err(Unsupported);
        }
        Ok(())
    }

    fn scan<const N: usize>(
        &mut self,
        mut header: &[u8],
        input: &[u8],
        output: &mut Option<Image>,
    ) -> Result<()> {
        if usize::from(byte(&mut header)?) != self.count {
            return Err(Unsupported);
        }
        for c in &mut self.components[..self.count] {
            if byte(&mut header)? != c.id {
                return Err(Unsupported);
            }
            let pair = byte(&mut header)?;
            c.dc = usize::from(pair >> 4);
            c.ac = usize::from(pair & 15);
            if c.dc > 1
                || c.ac > 1
                || self.quant[c.quant].is_none()
                || self.dc.get(c.dc).is_none_or(|t| t.symbols.is_empty())
                || self.ac.get(c.ac).is_none_or(|t| t.symbols.is_empty())
                || self.ac[c.ac]
                    .symbols
                    .iter()
                    .any(|&s| s & 15 == 0 && !matches!(s, 0 | 0xf0))
            {
                return Err(Invalid);
            }
        }
        if header != [0, 63, 0] {
            return Err(Invalid);
        }
        // Only baseline AC tables 0 and 1 can be selected here.
        let mut skip = [SkipTable::new(), SkipTable::new()];
        if N < 8 {
            for (table, dest) in self.ac.iter().zip(&mut skip) {
                table.prepare_skip(dest)?;
            }
        }
        let image = match output {
            Some(image) if image.source == (self.width, self.height) && image.scale == 8 / N => {
                image
            }
            Some(_) => return Err(Unsupported),
            None => output.insert(Image::scaled(self.width, self.height, 8 / N)?),
        };
        let mut bits = Bits {
            input,
            buffer: 0,
            left: 0,
        };
        let mut mcu = 0;
        let mut rst = 0;
        let (mw, mh) = (8 * self.hs, 8 * self.vs);
        // At most four luma blocks and one block of each chroma component.
        let mut blocks = [Block::<N>::EMPTY; 6];
        for top in (0..self.height).step_by(mh) {
            for left in (0..self.width).step_by(mw) {
                if self.restart != 0 && mcu == self.restart {
                    bits.finish(0xd0 + rst)?;
                    rst = (rst + 1) % 8;
                    for c in &mut self.components {
                        c.predictor = 0;
                    }
                    mcu = 0;
                }
                mcu += 1;
                for block in &mut blocks[..self.hs * self.vs] {
                    *block = self.block(0, &mut bits, &skip)?;
                }
                if self.count == 3 {
                    blocks[4] = self.block(1, &mut bits, &skip)?;
                    blocks[5] = self.block(2, &mut bits, &skip)?;
                }
                self.write_mcu(&blocks, left / (8 / N), top / (8 / N), image);
            }
        }
        bits.finish(0xd9)
    }

    fn write_mcu<const N: usize>(
        &self,
        blocks: &[Block<N>; 6],
        left: usize,
        top: usize,
        image: &mut Image,
    ) {
        for by in 0..self.vs {
            for bx in 0..self.hs {
                let (x, y) = (left + bx * N, top + by * N);
                if x >= image.width || y >= image.height {
                    continue;
                }
                let luma = &blocks[by * self.hs + bx];
                let w = N.min(image.width - x);
                let h = N.min(image.height - y);
                // Every 2x2 luma block in quarter-size 4:2:0 shares one
                // chroma pair. Convert it once and store both rows together.
                if N == 2 && self.hs == 2 && self.vs == 2 && w == 2 && h == 2 {
                    let delta = chroma(blocks[4].samples[by][bx], blocks[5].samples[by][bx]);
                    for row in 0..2 {
                        let start = ((y + row) * image.width + x) * 4;
                        let dst = image.pixels[start..start + 8].as_chunks_mut::<4>().0;
                        dst[0] = rgbx(luma.samples[row][0], delta);
                        dst[1] = rgbx(luma.samples[row][1], delta);
                    }
                    continue;
                }
                // A DC-only block with constant chroma needs one conversion.
                // Subsampling is always 1 or 2, so shifts select the shared sample.
                let color = |value, col: usize, row: usize| {
                    if self.count == 1 {
                        return [value, value, value, 255];
                    }
                    let u = (bx * N + col) >> (self.hs - 1);
                    let v = (by * N + row) >> (self.vs - 1);
                    rgbx(
                        value,
                        chroma(blocks[4].samples[v][u], blocks[5].samples[v][u]),
                    )
                };
                let solid = luma.constant
                    && (self.count == 1 || (blocks[4].constant && blocks[5].constant));
                let fill = solid.then(|| color(luma.samples[0][0], 0, 0));
                for row in 0..h {
                    let start = ((y + row) * image.width + x) * 4;
                    let dst = image.pixels[start..start + w * 4].as_chunks_mut::<4>().0;
                    if let Some(rgbx) = fill {
                        dst.fill(rgbx);
                    } else {
                        for (col, pixel) in dst.iter_mut().enumerate() {
                            *pixel = color(luma.samples[row][col], col, row);
                        }
                    }
                }
            }
        }
    }

    fn block<const N: usize>(
        &mut self,
        i: usize,
        bits: &mut Bits<'_>,
        skip: &[SkipTable; 2],
    ) -> Result<Block<N>> {
        let c = &mut self.components[i];
        let q = self.quant[c.quant].ok_or(Invalid)?;
        c.predictor += self.dc[c.dc].coefficient(bits)?.1;
        if !(-1024..=1023).contains(&c.predictor) {
            return Err(Invalid);
        }
        let mut coeff = [[0i64; N]; N];
        coeff[0][0] = i64::from(c.predictor) * i64::from(q[0]);
        let mut k = 1;
        let ac = &self.ac[c.ac];
        if N <= 2 {
            let values = ac.reduced_ac::<N>(1, bits, &skip[c.ac])?;
            if N == 2 {
                coeff[0][1] = i64::from(values as i16) * i64::from(q[1]);
                coeff[1][0] = i64::from((values >> 16) as i16) * i64::from(q[2]);
                coeff[1][1] = i64::from((values >> 48) as i16) * i64::from(q[4]);
            }
            return Ok(inverse(coeff, false));
        }
        // The last zigzag index in a 4x4 square is 24.
        let last = if N == 4 { 24 } else { 63 };
        while k <= last {
            let (symbol, value) = ac.coefficient(bits)?;
            if symbol == 0 {
                return Ok(inverse(coeff, k == 1));
            }
            k += usize::from(symbol >> 4);
            if k >= 64 {
                return Err(Invalid);
            }
            let pos = ZIGZAG[k];
            if pos / 8 < N && pos % 8 < N {
                coeff[pos / 8][pos % 8] = i64::from(value) * i64::from(q[k]);
            }
            k += 1;
        }
        if N < 8 {
            ac.reduced_ac::<N>(k, bits, &skip[c.ac])?;
        }
        Ok(inverse(coeff, k == 1))
    }
}

fn inverse<const N: usize>(coeff: [[i64; N]; N], constant: bool) -> Block<N> {
    if N == 1 || constant {
        let value = (((coeff[0][0] + 4) >> 3) + 128).clamp(0, 255) as u8;
        return Block {
            samples: [[value; N]; N],
            constant: true,
        };
    }
    Block {
        samples: idct(coeff),
        constant: false,
    }
}

#[inline]
fn chroma(cb: u8, cr: u8) -> [i32; 3] {
    let (cb, cr) = (i32::from(cb) - 128, i32::from(cr) - 128);
    [91881 * cr, -22554 * cb - 46802 * cr, 116130 * cb].map(|d| (d + 32768) >> 16)
}

#[inline]
fn rgbx(y: u8, [r, g, b]: [i32; 3]) -> [u8; 4] {
    let channel = |delta: i32| (i32::from(y) + delta).clamp(0, 255) as u8;
    [channel(r), channel(g), channel(b), 255]
}

// Separable inverse DCT. Q12 sqrt(2)*cos((2*x+1)*k*pi/16), DC scaled by 1.
// Mirrored outputs share the even terms and negate the odd ones. With 11-bit
// coefficients and 8-bit quantizers even two unrounded passes fit in i64.
fn idct_line([a, b, c, d, e, f, g, h]: [i64; 8]) -> [i64; 8] {
    let sum = (a + e) << 12;
    let diff = (a - e) << 12;
    let r = 5352 * c + 2217 * g;
    let s = 2217 * c - 5352 * g;
    let odd0 = 5681 * b + 4816 * d + 3218 * f + 1130 * h;
    let odd1 = 4816 * b - 1130 * d - 5681 * f - 3218 * h;
    let odd2 = 3218 * b - 5681 * d + 1130 * f + 4816 * h;
    let odd3 = 1130 * b - 3218 * d + 4816 * f - 5681 * h;
    [
        sum + r + odd0,
        diff + s + odd1,
        diff - s + odd2,
        sum - r + odd3,
        sum - r - odd3,
        diff - s - odd2,
        diff + s - odd1,
        sum + r - odd0,
    ]
}

// Evaluate the low-frequency inverse transform on an N x N grid. The
// normalization remains 1/8 because the encoder used 8 x 8 blocks.
#[inline]
fn transform<const N: usize>(values: [i64; N]) -> [i64; N] {
    let mut out = [0; N];
    if N == 1 {
        out[0] = values[0] << 12;
    } else if N == 2 {
        out[0] = (values[0] + values[1]) << 12;
        out[1] = (values[0] - values[1]) << 12;
    } else if N == 4 {
        let sum = (values[0] + values[2]) << 12;
        let diff = (values[0] - values[2]) << 12;
        let a = 5352 * values[1] + 2217 * values[3];
        let b = 2217 * values[1] - 5352 * values[3];
        out[0] = sum + a;
        out[1] = diff + b;
        out[2] = diff - b;
        out[3] = sum - a;
    } else {
        out.copy_from_slice(&idct_line(core::array::from_fn(|i| values[i])));
    }
    out
}

fn idct<const N: usize>(mut rows: [[i64; N]; N]) -> [[u8; N]; N] {
    for row in &mut rows {
        *row = transform(*row);
    }
    let mut samples = [[0; N]; N];
    for x in 0..N {
        let column = transform::<N>(core::array::from_fn(|y| rows[y][x]));
        for y in 0..N {
            samples[y][x] = (((column[y] + (1 << 26)) >> 27) + 128).clamp(0, 255) as u8;
        }
    }
    samples
}
