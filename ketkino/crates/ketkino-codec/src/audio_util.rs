//! Helpers shared by the audio adapters.

/// Reorders planar channels from a codec's order to Ketkino's (L R C LFE Ls Rs ...): output
/// channel `i` is input channel `order[i]`. Falls back to the input order if the counts differ.
pub(crate) fn reorder(planes: Vec<Vec<f32>>, order: &[usize]) -> Vec<Vec<f32>> {
    if order.len() != planes.len() {
        return planes;
    }
    order.iter().map(|&i| planes[i].clone()).collect()
}

/// AAC element order (C L R Ls Rs LFE ...) to Ketkino's.
pub(crate) fn aac_order(channels: usize) -> Vec<usize> {
    match channels {
        3 => vec![1, 2, 0],
        4 => vec![1, 2, 0, 3],
        5 => vec![1, 2, 0, 3, 4],
        6 => vec![1, 2, 0, 5, 3, 4],
        8 => vec![3, 4, 0, 7, 5, 6, 1, 2],
        n => (0..n).collect(),
    }
}

/// Vorbis/Opus order (L C R ...) to Ketkino's.
pub(crate) fn vorbis_order(channels: usize) -> Vec<usize> {
    match channels {
        3 => vec![0, 2, 1],
        5 => vec![0, 2, 1, 3, 4],
        6 => vec![0, 2, 1, 5, 3, 4],
        8 => vec![0, 2, 1, 7, 5, 6, 3, 4],
        n => (0..n).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_one_orders() {
        let planes: Vec<Vec<f32>> = (0..6).map(|c| vec![c as f32]).collect();
        // AAC: C L R Ls Rs LFE -> L R C LFE Ls Rs
        let got: Vec<f32> = reorder(planes.clone(), &aac_order(6)).iter().map(|p| p[0]).collect();
        assert_eq!(got, [1.0, 2.0, 0.0, 5.0, 3.0, 4.0]);
        // Vorbis: L C R Ls Rs LFE -> L R C LFE Ls Rs
        let got: Vec<f32> = reorder(planes, &vorbis_order(6)).iter().map(|p| p[0]).collect();
        assert_eq!(got, [0.0, 2.0, 1.0, 5.0, 3.0, 4.0]);
    }
}
