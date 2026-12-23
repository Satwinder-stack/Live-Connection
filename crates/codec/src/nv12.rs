//! I420 → NV12, the input format hardware encoders want.

/// Size in bytes of a `width`×`height` 4:2:0 frame (I420 and NV12 alike).
pub fn yuv420_size(width: u32, height: u32) -> usize {
    (width as usize) * (height as usize) * 3 / 2
}

/// Writes the NV12 form of a tightly packed I420 frame into `dst`: the Y plane unchanged,
/// then U and V interleaved.
///
/// # Panics
///
/// If the dimensions are odd or either buffer is not exactly [`yuv420_size`] bytes.
pub fn i420_to_nv12_into(i420: &[u8], width: u32, height: u32, dst: &mut [u8]) {
    assert!(
        width.is_multiple_of(2) && height.is_multiple_of(2),
        "4:2:0 needs even dimensions"
    );
    let size = yuv420_size(width, height);
    assert_eq!(i420.len(), size, "I420 buffer size");
    assert_eq!(dst.len(), size, "NV12 buffer size");
    let y = (width as usize) * (height as usize);
    let c = y / 4;
    dst[..y].copy_from_slice(&i420[..y]);
    let (u, v) = (&i420[y..y + c], &i420[y + c..]);
    for (pair, (&u, &v)) in dst[y..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(u.iter().zip(v))
    {
        pair[0] = u;
        pair[1] = v;
    }
}

/// [`i420_to_nv12_into`] into a new buffer.
pub fn i420_to_nv12(i420: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![0u8; yuv420_size(width, height)];
    i420_to_nv12_into(i420, width, height, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaves_chroma() {
        // 4x2: Y = 0..8, U = [100, 101], V = [200, 201].
        let mut i420: Vec<u8> = (0..8).collect();
        i420.extend([100, 101, 200, 201]);
        let nv12 = i420_to_nv12(&i420, 4, 2);
        assert_eq!(&nv12[..8], &i420[..8]);
        assert_eq!(&nv12[8..], &[100, 200, 101, 201]);
    }

    #[test]
    fn full_hd_size() {
        assert_eq!(yuv420_size(1920, 1080), 3_110_400);
        let nv12 = i420_to_nv12(&vec![7; yuv420_size(1920, 1080)], 1920, 1080);
        assert!(nv12.iter().all(|&b| b == 7));
    }

    #[test]
    #[should_panic(expected = "I420 buffer size")]
    fn rejects_wrong_size() {
        i420_to_nv12(&[0; 5], 4, 2);
    }
}
