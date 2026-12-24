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
    buffer: u32,
    left: u8,
}

impl Bits<'_> {
    fn read(&mut self, n: u8) -> Result<u32> {
        while self.left < n {
            let b = byte(&mut self.input)?;
            if b == 0xff && byte(&mut self.input)? != 0 {
                return Err(Invalid);
            }
            self.buffer = self.buffer << 8 | u32::from(b);
            self.left += 8;
        }
        self.left -= n;
        Ok((self.buffer >> self.left) & ((1 << n) - 1))
    }

    fn signed(&mut self, n: u8) -> Result<i32> {
        if n == 0 {
            return Ok(0);
        }
        let value = self.read(n)? as i32;
        Ok(if value < 1 << (n - 1) {
            value + 1 - (1 << n)
        } else {
            value
        })
    }

    fn align(&mut self) -> Result<()> {
        let pad = (1 << self.left) - 1;
        if self.left >= 8 || self.buffer & pad != pad {
            return Err(Invalid);
        }
        self.left = 0;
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

#[derive(Clone, Copy)]
struct Huffman<'a> {
    end: [u32; 16],
    offset: [i32; 16],
    symbols: &'a [u8],
    // Code length and symbol for prefixes that resolve in at most eight bits.
    prefix: [(u8, u8); 256],
}

impl Default for Huffman<'_> {
    fn default() -> Self {
        Self {
            end: [0; 16],
            offset: [0; 16],
            symbols: &[],
            prefix: [(0, 0); 256],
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
                table
                    .prefix
                    .get_mut(start..end)
                    .ok_or(Invalid)?
                    .fill((i as u8 + 1, symbol));
                start = end;
            }
        }
        Ok(table)
    }

    fn symbol(&self, bits: &mut Bits<'_>) -> Result<u8> {
        // Never prefetch a marker. The bit reader handles stuffed FF bytes,
        // long codes and short tails immediately before EOI or a restart.
        if bits.left < 8
            && let Some((&b, rest)) = bits.input.split_first()
            && b != 0xff
        {
            bits.input = rest;
            bits.buffer = bits.buffer << 8 | u32::from(b);
            bits.left += 8;
        }
        if bits.left >= 8 {
            let key = (bits.buffer >> (bits.left - 8)) as u8;
            let (len, value) = self.prefix[usize::from(key)];
            if len != 0 {
                bits.left -= len;
                return Ok(value);
            }
        }
        let mut code = 0;
        for i in 0..16 {
            code = (code << 1) | bits.read(1)?;
            if code < self.end[i] {
                let index = code as i32 + self.offset[i];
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

#[derive(Clone, Copy, Default)]
struct Block {
    samples: [[u8; 8]; 8],
    constant: bool,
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

pub(super) fn decode(mut input: &[u8], limits: Limits) -> Result<Image> {
    let mut dec = Decoder::default();
    let mut scans = None;
    loop {
        let tag = marker(&mut input)?;
        if tag == 0xd9 {
            let frame: progressive::Frame = scans.ok_or(Invalid)?;
            return frame.render(&dec);
        }
        let len = word(&mut input)?.checked_sub(2).ok_or(Invalid)?;
        let mut body = take(&mut input, len)?;
        match tag {
            0xc0 | 0xc2 if dec.count == 0 => {
                dec.frame(&mut body)?;
                limits.check(dec.width, dec.height)?;
                if tag == 0xc2 {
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
                return dec.scan(body, input);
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

    fn scan(&mut self, mut header: &[u8], input: &[u8]) -> Result<Image> {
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
        let mut image = Image::new(self.width, self.height)?;
        let mut bits = Bits {
            input,
            buffer: 0,
            left: 0,
        };
        let mut mcu = 0;
        let mut rst = 0;
        let (mw, mh) = (8 * self.hs, 8 * self.vs);
        // At most four luma blocks and one block of each chroma component.
        let mut blocks = [Block::default(); 6];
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
                    *block = self.block(0, &mut bits)?;
                }
                if self.count == 3 {
                    blocks[4] = self.block(1, &mut bits)?;
                    blocks[5] = self.block(2, &mut bits)?;
                }
                self.write_mcu(&blocks, left, top, &mut image);
            }
        }
        bits.finish(0xd9)?;
        Ok(image)
    }

    fn write_mcu(&self, blocks: &[Block; 6], left: usize, top: usize, image: &mut Image) {
        for by in 0..self.vs {
            for bx in 0..self.hs {
                let (x, y) = (left + bx * 8, top + by * 8);
                if x >= self.width || y >= self.height {
                    continue;
                }
                let luma = &blocks[by * self.hs + bx];
                let w = 8.min(self.width - x);
                let h = 8.min(self.height - y);
                // A DC-only block with constant chroma needs one conversion.
                // Subsampling is always 1 or 2, so shifts select the shared sample.
                let color = |value, col: usize, row: usize| {
                    if self.count == 1 {
                        return [value, value, value, 255];
                    }
                    let u = (bx * 8 + col) >> (self.hs - 1);
                    let v = (by * 8 + row) >> (self.vs - 1);
                    ycbcr(value, blocks[4].samples[v][u], blocks[5].samples[v][u])
                };
                let solid = luma.constant
                    && (self.count == 1 || (blocks[4].constant && blocks[5].constant));
                let fill = solid.then(|| color(luma.samples[0][0], 0, 0));
                for row in 0..h {
                    let start = ((y + row) * self.width + x) * 4;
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

    fn block(&mut self, i: usize, bits: &mut Bits<'_>) -> Result<Block> {
        let c = &mut self.components[i];
        let q = self.quant[c.quant].ok_or(Invalid)?;
        let n = self.dc[c.dc].symbol(bits)?;
        c.predictor += bits.signed(n)?;
        if !(-1024..=1023).contains(&c.predictor) {
            return Err(Invalid);
        }
        let mut coeff = [0i64; 64];
        coeff[0] = i64::from(c.predictor) * i64::from(q[0]);
        let mut k = 1;
        while k < 64 {
            let symbol = self.ac[c.ac].symbol(bits)?;
            if symbol == 0 {
                break;
            }
            k += usize::from(symbol >> 4);
            if k >= 64 {
                return Err(Invalid);
            }
            coeff[ZIGZAG[k]] = i64::from(bits.signed(symbol & 15)?) * i64::from(q[k]);
            k += 1;
        }
        Ok(inverse(coeff, k == 1))
    }
}

fn inverse(coeff: [i64; 64], constant: bool) -> Block {
    if constant {
        let value = (((coeff[0] + 4) >> 3) + 128).clamp(0, 255) as u8;
        return Block {
            samples: [[value; 8]; 8],
            constant: true,
        };
    }
    Block {
        samples: idct(coeff),
        constant: false,
    }
}

fn ycbcr(y: u8, cb: u8, cr: u8) -> [u8; 4] {
    let (cb, cr) = (i32::from(cb) - 128, i32::from(cr) - 128);
    let channel = |delta: i32| (i32::from(y) + ((delta + 32768) >> 16)).clamp(0, 255) as u8;
    [
        channel(91881 * cr),
        channel(-22554 * cb - 46802 * cr),
        channel(116130 * cb),
        255,
    ]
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

fn idct(mut data: [i64; 64]) -> [[u8; 8]; 8] {
    let rows = data.as_chunks_mut::<8>().0;
    for row in rows.iter_mut() {
        *row = idct_line(*row);
    }
    let mut samples = [[0; 8]; 8];
    for x in 0..8 {
        let column = idct_line(core::array::from_fn(|y| rows[y][x]));
        for y in 0..8 {
            samples[y][x] = (((column[y] + (1 << 26)) >> 27) + 128).clamp(0, 255) as u8;
        }
    }
    samples
}
