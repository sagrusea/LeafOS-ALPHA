//! Progressive Huffman scans. Each plane keeps its quantized blocks in
//! zigzag order. Only interleaved scans include the padded edge blocks.
use super::*;
use alloc::vec::Vec;

type Coefficients = [i16; 64];
// Map retained frequency coordinates directly to the scan's zigzag order.
const SCAN_INDEX: [usize; 64] = {
    let mut index = [0; 64];
    let mut k = 0;
    while k < 64 {
        index[ZIGZAG[k]] = k;
        k += 1;
    }
    index
};
const UNSEEN: u8 = 255;

struct Plane<'a> {
    h: usize,
    v: usize,
    stride: usize,
    blocks: Vec<Coefficients>,
    // The quantizer in force at the first scan stays with this component.
    quant: Option<&'a [u8]>,
    approximation: [u8; 64],
}

pub(super) struct Frame<'a> {
    planes: Vec<Plane<'a>>,
    cols: usize,
    rows: usize,
}

struct Band {
    start: usize,
    end: usize,
    high: u8,
    low: u8,
}

impl<'a> Frame<'a> {
    pub(super) fn new(dec: &Decoder, limits: Limits) -> Result<Self> {
        let cols = dec.width.div_ceil(8 * dec.hs);
        let rows = dec.height.div_ceil(8 * dec.vs);
        let mut planes = Vec::new();
        planes.try_reserve_exact(dec.count).map_err(|_| NoMemory)?;
        let mut remaining = limits.coefficients / size_of::<Coefficients>();
        for i in 0..dec.count {
            let (h, v) = if i == 0 { (dec.hs, dec.vs) } else { (1, 1) };
            let stride = cols * h;
            let count = stride * rows * v;
            remaining = remaining.checked_sub(count).ok_or(TooLarge)?;
            planes.push(Plane {
                h,
                v,
                stride,
                blocks: Vec::new(),
                quant: None,
                approximation: [UNSEEN; 64],
            });
        }
        Ok(Self { planes, cols, rows })
    }

    pub(super) fn scan(
        &mut self,
        dec: &Decoder<'a>,
        mut header: &[u8],
        input: &mut &[u8],
    ) -> Result<()> {
        let count = usize::from(byte(&mut header)?);
        if count == 0 || count > dec.count {
            return Err(Invalid);
        }
        let selectors = take(&mut header, 2 * count)?;
        let start = usize::from(byte(&mut header)?);
        let end = usize::from(byte(&mut header)?);
        let approx = byte(&mut header)?;
        let (high, low) = (approx >> 4, approx & 15);
        if !header.is_empty()
            || start > end
            || end >= 64
            || (start == 0 && end != 0)
            || (start != 0 && count != 1)
            || high > 13
            || low > 13
            || (high != 0 && high != low + 1)
        {
            return Err(Invalid);
        }
        let band = Band {
            start,
            end,
            high,
            low,
        };
        let mut selected = [(0, 0); 3];
        for (pair, slot) in selectors.chunks_exact(2).zip(&mut selected) {
            let i = dec.components[..dec.count]
                .iter()
                .position(|c| c.id == pair[0])
                .ok_or(Invalid)?;
            let (dc, ac) = (usize::from(pair[1] >> 4), usize::from(pair[1] & 15));
            // Some encoders retain a valid table number in the unused nibble.
            if dc >= 4 || ac >= 4 {
                return Err(Invalid);
            }
            if start == 0 {
                if high == 0 && dec.dc[dc].symbols.is_empty() {
                    return Err(Invalid);
                }
                *slot = (i, dc);
            } else {
                if dec.ac[ac].symbols.is_empty() {
                    return Err(Invalid);
                }
                *slot = (i, ac);
            }
            let p = &mut self.planes[i];
            if start > 0 && p.approximation[0] == UNSEEN {
                return Err(Invalid);
            }
            // Also rejects duplicate selectors and overlapping initial scans.
            let expected = if high == 0 { UNSEEN } else { high };
            for level in &mut p.approximation[start..=end] {
                if *level != expected {
                    return Err(Invalid);
                }
                *level = low;
            }
            if p.quant.is_none() {
                p.quant = Some(dec.quant[dec.components[i].quant].ok_or(Invalid)?);
                let len = p.stride * self.rows * p.v;
                p.blocks.try_reserve_exact(len).map_err(|_| NoMemory)?;
                p.blocks.resize(len, [0; 64]);
            }
        }
        let (cols, rows) = if count == 1 {
            let p = &self.planes[selected[0].0];
            (
                (dec.width * p.h).div_ceil(8 * dec.hs),
                (dec.height * p.v).div_ceil(8 * dec.vs),
            )
        } else {
            (self.cols, self.rows)
        };
        let mut bits = Bits {
            input,
            buffer: 0,
            left: 0,
        };
        let mut predictors = [0; 3];
        let mut eob = 0;
        let mut rst = 0;
        for y in 0..rows {
            for x in 0..cols {
                let mcu = y * cols + x;
                if dec.restart != 0 && mcu != 0 && mcu % dec.restart == 0 {
                    if eob != 0 {
                        return Err(Invalid);
                    }
                    bits.finish(0xd0 + rst)?;
                    rst = (rst + 1) % 8;
                    predictors = [0; 3];
                }
                for &(i, table) in &selected[..count] {
                    let p = &mut self.planes[i];
                    let (h, v) = if count == 1 { (1, 1) } else { (p.h, p.v) };
                    for by in 0..v {
                        for bx in 0..h {
                            let index = (y * v + by) * p.stride + x * h + bx;
                            let block = p.blocks.get_mut(index).ok_or(Invalid)?;
                            if start == 0 {
                                if high == 0 {
                                    let n = dec.dc[table].symbol(&mut bits)?;
                                    predictors[i] += bits.signed(n)?;
                                    block[0] = shifted(predictors[i], low)?;
                                } else {
                                    block[0] |= (bits.read(1)? as i16) << low;
                                }
                            } else {
                                band.ac(block, &dec.ac[table], &mut bits, &mut eob)?;
                            }
                        }
                    }
                }
            }
        }
        if eob != 0 {
            return Err(Invalid);
        }
        bits.align()?;
        *input = bits.input;
        Ok(())
    }

    pub(super) fn render<const N: usize>(self, dec: &Decoder) -> Result<Image> {
        if self.planes.iter().any(|p| p.quant.is_none()) {
            return Err(Invalid);
        }
        let mut image = Image::scaled(dec.width, dec.height, 8 / N)?;
        let mut blocks = [Block::<N>::EMPTY; 6];
        for y in 0..self.rows {
            for x in 0..self.cols {
                for (i, p) in self.planes.iter().enumerate() {
                    let q = p.quant.ok_or(Invalid)?;
                    for by in 0..p.v {
                        for bx in 0..p.h {
                            let block = &p.blocks[(y * p.v + by) * p.stride + x * p.h + bx];
                            let coeff = core::array::from_fn(|row| {
                                core::array::from_fn(|col| {
                                    let k = SCAN_INDEX[row * 8 + col];
                                    i64::from(block[k]) * i64::from(q[k])
                                })
                            });
                            let slot = if i == 0 { by * p.h + bx } else { 3 + i };
                            blocks[slot] =
                                inverse(coeff, N == 8 && block[1..].iter().all(|&n| n == 0));
                        }
                    }
                }
                dec.write_mcu(&blocks, x * N * dec.hs, y * N * dec.vs, &mut image);
            }
        }
        Ok(image)
    }
}

fn shifted(value: i32, low: u8) -> Result<i16> {
    let n = value << low;
    if !(-1024..=1023).contains(&n) {
        return Err(Invalid);
    }
    Ok(n as i16)
}

impl Band {
    fn correct(&self, n: &mut i16, bits: &mut Bits) -> Result<()> {
        if self.high != 0 && *n != 0 && bits.read(1)? != 0 {
            let step = 1 << self.low;
            *n = shifted(i32::from(*n) + if *n > 0 { step } else { -step }, 0)?;
        }
        Ok(())
    }

    fn ac(
        &self,
        block: &mut Coefficients,
        table: &Huffman,
        bits: &mut Bits,
        eob: &mut u32,
    ) -> Result<()> {
        let mut k = self.start;
        while k <= self.end && *eob == 0 {
            let symbol = table.symbol(bits)?;
            let (run, size) = (symbol >> 4, symbol & 15);
            if size == 0 && run != 15 {
                *eob = (1 << run) + bits.read(run)?;
                break;
            }
            if self.high != 0 && size > 1 {
                return Err(Invalid);
            }
            // A refinement sign precedes correction bits. Runs count only
            // zero coefficients. ZRL consumes sixteen zeros without insertion.
            let value = shifted(bits.signed(size)?, self.low)?;
            let mut zeros = run;
            loop {
                if k > self.end {
                    return Err(Invalid);
                }
                let n = &mut block[k];
                k += 1;
                if *n != 0 {
                    self.correct(n, bits)?;
                } else if zeros == 0 {
                    *n = value;
                    break;
                } else {
                    zeros -= 1;
                }
            }
        }
        if *eob > 0 {
            if self.high != 0 {
                for n in &mut block[k..=self.end] {
                    self.correct(n, bits)?;
                }
            }
            *eob -= 1;
        }
        Ok(())
    }
}
