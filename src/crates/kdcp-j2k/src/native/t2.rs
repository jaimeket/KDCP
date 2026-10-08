//! Tier-2: packet headers (B.10) with tag trees and bit stuffing.

/// Packet-header bit writer with JPEG2000 bit stuffing (a 0 bit after every 0xFF byte).
pub struct BitWriter {
    buf: u32,
    ct: u32,
    pub out: Vec<u8>,
}

impl Default for BitWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl BitWriter {
    pub fn new() -> Self {
        BitWriter {
            buf: 0,
            ct: 8,
            out: Vec::new(),
        }
    }

    fn byte_out(&mut self) {
        self.buf = (self.buf << 8) & 0xffff;
        self.ct = if self.buf == 0xff00 { 7 } else { 8 };
        self.out.push((self.buf >> 8) as u8);
    }

    pub fn put_bit(&mut self, bit: u32) {
        if self.ct == 0 {
            self.byte_out();
        }
        self.ct -= 1;
        self.buf |= bit << self.ct;
    }

    pub fn put_bits(&mut self, value: u32, n: u32) {
        for i in (0..n).rev() {
            self.put_bit((value >> i) & 1);
        }
    }

    pub fn flush(mut self) -> Vec<u8> {
        self.byte_out();
        if self.ct == 7 {
            self.byte_out();
        }
        self.out
    }
}

/// Tag tree (B.10.2) over a `w × h` grid of leaves.
pub struct TagTree {
    /// Nodes level by level, leaves first.
    nodes: Vec<Node>,
    parent: Vec<Option<usize>>,
}

#[derive(Clone, Copy)]
struct Node {
    value: i32,
    low: i32,
    known: bool,
}

impl TagTree {
    pub fn new(w: usize, h: usize) -> Self {
        let mut sizes = vec![(w, h)];
        while sizes.last().is_some_and(|&(a, b)| a * b > 1) {
            let (a, b) = *sizes.last().expect("non-empty");
            sizes.push((a.div_ceil(2), b.div_ceil(2)));
        }
        let mut offsets = Vec::new();
        let mut total = 0;
        for &(a, b) in &sizes {
            offsets.push(total);
            total += a * b;
        }
        let mut parent = vec![None; total];
        for (lvl, &(a, b)) in sizes.iter().enumerate().take(sizes.len() - 1) {
            let (na, _) = sizes[lvl + 1];
            for y in 0..b {
                for x in 0..a {
                    parent[offsets[lvl] + y * a + x] =
                        Some(offsets[lvl + 1] + (y / 2) * na + x / 2);
                }
            }
        }
        TagTree {
            nodes: vec![
                Node {
                    value: 999,
                    low: 0,
                    known: false
                };
                total
            ],
            parent,
        }
    }

    /// Sets a leaf value and propagates minima to the root.
    pub fn set_value(&mut self, leaf: usize, value: i32) {
        let mut n = Some(leaf);
        while let Some(i) = n {
            if self.nodes[i].value <= value {
                break;
            }
            self.nodes[i].value = value;
            n = self.parent[i];
        }
    }

    /// Encodes information about `leaf` up to `threshold` (B.10.2, as OpenJPEG implements it).
    pub fn encode(&mut self, bw: &mut BitWriter, leaf: usize, threshold: i32) {
        let mut stack = Vec::with_capacity(16);
        let mut node = leaf;
        while let Some(p) = self.parent[node] {
            stack.push(node);
            node = p;
        }
        let mut low = 0;
        loop {
            let n = &mut self.nodes[node];
            if low > n.low {
                n.low = low;
            } else {
                low = n.low;
            }
            while low < threshold {
                if low >= n.value {
                    if !n.known {
                        bw.put_bit(1);
                        n.known = true;
                    }
                    break;
                }
                bw.put_bit(0);
                low += 1;
            }
            n.low = low;
            match stack.pop() {
                Some(next) => node = next,
                None => break,
            }
        }
    }
}

/// One code-block's contribution to a (single-layer) packet.
pub struct BlockContribution<'a> {
    /// Number of coding passes included (0 = not included).
    pub passes: u32,
    pub data: &'a [u8],
    /// Missing most-significant bit-planes: M_b − coded bit-planes.
    pub zero_bitplanes: i32,
}

/// Codes a precinct's packet (layer 0, no SOP/EPH): header followed by the block data.
/// `bands` holds, per subband in the precinct, the code-block grid size and contributions in
/// raster order.
pub fn encode_packet(bands: &[(usize, usize, Vec<BlockContribution>)]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.put_bit(1); // non-empty packet (as OpenJPEG always writes)
    for (gw, gh, blocks) in bands {
        if blocks.is_empty() {
            continue;
        }
        let mut incl = TagTree::new(*gw, *gh);
        let mut imsb = TagTree::new(*gw, *gh);
        for (i, b) in blocks.iter().enumerate() {
            if b.passes > 0 {
                incl.set_value(i, 0);
            }
            imsb.set_value(i, b.zero_bitplanes);
        }
        for (i, b) in blocks.iter().enumerate() {
            incl.encode(&mut bw, i, 1);
            if b.passes == 0 {
                continue;
            }
            imsb.encode(&mut bw, i, 999);
            put_num_passes(&mut bw, b.passes);
            let len = b.data.len() as u32;
            let log_passes = 31 - b.passes.leading_zeros();
            let mut lblock = 3u32;
            let needed = if len == 0 {
                1
            } else {
                32 - len.leading_zeros()
            };
            let increment = needed.saturating_sub(lblock + log_passes);
            for _ in 0..increment {
                bw.put_bit(1);
            }
            bw.put_bit(0);
            lblock += increment;
            bw.put_bits(len, lblock + log_passes);
        }
    }
    let mut out = bw.flush();
    for (_, _, blocks) in bands {
        for b in blocks {
            if b.passes > 0 {
                out.extend_from_slice(b.data);
            }
        }
    }
    out
}

/// Codeword for the number of coding passes, Table B.4.
fn put_num_passes(bw: &mut BitWriter, n: u32) {
    match n {
        1 => bw.put_bits(0, 1),
        2 => bw.put_bits(2, 2),
        3..=5 => bw.put_bits(0xc | (n - 3), 4),
        6..=36 => bw.put_bits(0x1e0 | (n - 6), 9),
        _ => bw.put_bits(0xff80 | (n - 37), 16),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_stuffing_after_ff() {
        let mut bw = BitWriter::new();
        bw.put_bits(0xff, 8);
        bw.put_bits(0x7f, 7); // only 7 bits fit after 0xFF
        let out = bw.flush();
        assert_eq!(out[0], 0xff);
        assert_eq!(out[1], 0x7f);
    }

    #[test]
    fn tag_tree_single_leaf() {
        // Value 2, threshold 3: emits 0,0,1.
        let mut t = TagTree::new(1, 1);
        t.set_value(0, 2);
        let mut bw = BitWriter::new();
        t.encode(&mut bw, 0, 3);
        assert_eq!(bw.flush()[0], 0b0010_0000);
    }
}
