//! The reversible 5/3 wavelet (ISO/IEC 15444-1 Annex F.4.8.1): integer lifting, so a decoder
//! gets every sample back exactly. Same subband layout as the 9/7 transform: after each level the
//! low-pass samples come first.

/// Transforms `plane` (`w × h`, row-major) in place, `levels` times.
pub fn forward_2d(plane: &mut [i32], w: usize, h: usize, levels: u32) {
    let (mut cw, mut ch) = (w, h);
    let mut tmp = vec![0i32; w * h];
    for _ in 0..levels {
        vertical(plane, &mut tmp, w, cw, ch);
        let mut row = vec![0i32; cw];
        for y in 0..ch {
            horizontal(&mut plane[y * w..y * w + cw], &mut row);
        }
        cw = cw.div_ceil(2);
        ch = ch.div_ceil(2);
    }
}

/// Mirrors an index into `0..n` (whole-sample symmetric extension, one step past the ends).
fn mirror(i: isize, n: usize) -> usize {
    let last = n as isize - 1;
    let i = i.abs();
    (if i > last { 2 * last - i } else { i }) as usize
}

/// `d = x − ⌊(a + b) / 2⌋`
fn predict(d: &mut [i32], x: &[i32], a: &[i32], b: &[i32]) {
    for (((d, x), a), b) in d.iter_mut().zip(x).zip(a).zip(b) {
        *d = x - ((a + b) >> 1);
    }
}

/// `s = x + ⌊(a + b + 2) / 4⌋`
fn update(s: &mut [i32], x: &[i32], a: &[i32], b: &[i32]) {
    for (((s, x), a), b) in s.iter_mut().zip(x).zip(a).zip(b) {
        *s = x + ((a + b + 2) >> 2);
    }
}

/// One level down the columns, a whole row at a time.
fn vertical(plane: &mut [i32], tmp: &mut [i32], stride: usize, cw: usize, ch: usize) {
    if ch < 2 {
        return; // a single row at an even position passes through
    }
    let low = ch.div_ceil(2);
    let row = |y: usize| y * stride..y * stride + cw;
    // High-pass rows, written where they end up.
    for i in 0..ch / 2 {
        let y = 2 * i + 1;
        predict(
            &mut tmp[row(low + i)],
            &plane[row(y)],
            &plane[row(y - 1)],
            &plane[row(mirror(y as isize + 1, ch))],
        );
    }
    let (lows, highs) = tmp.split_at_mut(low * stride);
    for i in 0..low {
        // High-pass neighbours of row 2i: rows 2i ± 1, mirrored at the ends.
        let y = 2 * i as isize;
        let (a, b) = (mirror(y - 1, ch) / 2, mirror(y + 1, ch) / 2);
        update(
            &mut lows[row(i)],
            &plane[row(2 * i)],
            &highs[row(a)],
            &highs[row(b)],
        );
    }
    for y in 0..ch {
        plane[row(y)].copy_from_slice(&tmp[row(y)]);
    }
}

fn horizontal(x: &mut [i32], tmp: &mut [i32]) {
    let n = x.len();
    if n < 2 {
        return;
    }
    let (s, d) = tmp.split_at_mut(n.div_ceil(2));
    for (i, d) in d.iter_mut().enumerate() {
        let y = 2 * i + 1;
        *d = x[y] - ((x[y - 1] + x[mirror(y as isize + 1, n)]) >> 1);
    }
    for (i, s) in s.iter_mut().enumerate() {
        let y = 2 * i as isize;
        let (a, b) = (d[mirror(y - 1, n) / 2], d[mirror(y + 1, n) / 2]);
        *s = x[2 * i] + ((a + b + 2) >> 2);
    }
    x.copy_from_slice(tmp);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inverse_1d(y: &[i32]) -> Vec<i32> {
        let n = y.len();
        if n < 2 {
            return y.to_vec();
        }
        let (s, d) = y.split_at(n.div_ceil(2));
        let mut x = vec![0; n];
        for i in 0..s.len() {
            let p = 2 * i as isize;
            x[2 * i] = s[i] - ((d[mirror(p - 1, n) / 2] + d[mirror(p + 1, n) / 2] + 2) >> 2);
        }
        for (i, d) in d.iter().enumerate() {
            let p = 2 * i + 1;
            x[p] = d + ((x[p - 1] + x[mirror(p as isize + 1, n)]) >> 1);
        }
        x
    }

    #[test]
    fn reverses_exactly_and_rows_match_columns() {
        for n in 1..40usize {
            let x: Vec<i32> = (0..n).map(|i| ((i * 7919) % 4096) as i32 - 2048).collect();
            let (mut y, mut tmp) = (x.clone(), vec![0; n]);
            horizontal(&mut y, &mut tmp);
            assert_eq!(inverse_1d(&y), x, "length {n}");
            let (mut col, mut tmp) = (x.clone(), vec![0; n]);
            vertical(&mut col, &mut tmp, 1, 1, n);
            assert_eq!(col, y, "length {n}");
        }
    }

    #[test]
    fn a_flat_picture_is_all_low_pass() {
        let mut p = vec![100; 13 * 9];
        forward_2d(&mut p, 13, 9, 2);
        for (i, v) in p.iter().enumerate() {
            let low = i % 13 < 4 && i / 13 < 3;
            assert_eq!(*v, if low { 100 } else { 0 }, "{i}");
        }
    }
}
