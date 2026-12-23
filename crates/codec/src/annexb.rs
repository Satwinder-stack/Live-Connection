//! H.264 Annex B helpers: NAL unit parsing, access-unit normalisation, codec strings.
//!
//! Hardware encoders differ in what they put around a frame: some emit access unit delimiters,
//! some only send SPS/PPS once. [`Normalizer`] turns every encoder's output into the same shape
//! openh264 produces, which the viewer relies on: 4-byte start codes, and on every IDR the SPS
//! and PPS first, so a decoder can join at any keyframe.

/// NAL unit types used here.
pub mod nal {
    /// Coded slice of a non-IDR picture.
    pub const SLICE: u8 = 1;
    /// Coded slice of an IDR picture.
    pub const IDR: u8 = 5;
    /// Supplemental enhancement information.
    pub const SEI: u8 = 6;
    /// Sequence parameter set.
    pub const SPS: u8 = 7;
    /// Picture parameter set.
    pub const PPS: u8 = 8;
    /// Access unit delimiter.
    pub const AUD: u8 = 9;
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Splits an Annex B byte stream into NAL units (without start codes). Accepts 3- and 4-byte
/// start codes. Bytes before the first start code are ignored.
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // (start of start code, start of payload)
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let code_start = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((code_start, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(k, &(_, payload))| {
            let end = starts.get(k + 1).map_or(data.len(), |&(next, _)| next);
            // Trailing zero bytes belong to the next start code or are padding.
            let mut end = end;
            while end > payload && data[end - 1] == 0 {
                end -= 1;
            }
            &data[payload..end]
        })
        .filter(|n| !n.is_empty())
        .collect()
}

/// NAL unit type of a NAL (first byte, low 5 bits).
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1f)
}

/// True if the access unit contains an IDR slice.
pub fn is_idr(au: &[u8]) -> bool {
    nal_units(au).iter().any(|n| nal_type(n) == nal::IDR)
}

/// WebCodecs codec string `avc1.PPCCLL` from the first SPS in `data` (Annex B): profile_idc,
/// constraint flags and level_idc, as hex. `None` if there is no complete SPS.
pub fn avc1_codec_string(data: &[u8]) -> Option<String> {
    let sps = nal_units(data)
        .into_iter()
        .find(|n| nal_type(n) == nal::SPS)?;
    let b = sps.get(1..4)?;
    Some(format!("avc1.{:02x}{:02x}{:02x}", b[0], b[1], b[2]))
}

/// Rewrites encoder output into a consistent shape (see the module docs).
#[derive(Debug, Default, Clone)]
pub struct Normalizer {
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

impl Normalizer {
    /// A normaliser with no parameter sets seen yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Learns SPS/PPS from out-of-band data (e.g. Media Foundation's
    /// `MF_MT_MPEG_SEQUENCE_HEADER`), for encoders that do not repeat them in-band.
    pub fn seed(&mut self, annex_b: &[u8]) {
        for n in nal_units(annex_b) {
            self.remember(n);
        }
    }

    fn remember(&mut self, n: &[u8]) {
        match nal_type(n) {
            nal::SPS => self.sps = Some(n.to_vec()),
            nal::PPS => self.pps = Some(n.to_vec()),
            _ => {}
        }
    }

    /// Normalises one access unit. Returns the new bytes and whether it is a keyframe (has an
    /// IDR slice). Access unit delimiters are dropped. In-band SPS/PPS update the cache and,
    /// on keyframes, the current SPS and PPS are always placed first.
    pub fn normalize(&mut self, au: &[u8]) -> (Vec<u8>, bool) {
        let nals = nal_units(au);
        for n in &nals {
            self.remember(n);
        }
        let keyframe = nals.iter().any(|n| nal_type(n) == nal::IDR);
        let mut out = Vec::with_capacity(au.len() + 64);
        if keyframe {
            for ps in [&self.sps, &self.pps].into_iter().flatten() {
                out.extend_from_slice(&START_CODE);
                out.extend_from_slice(ps);
            }
        }
        for n in nals {
            if matches!(nal_type(n), nal::AUD | nal::SPS | nal::PPS) {
                continue;
            }
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(n);
        }
        (out, keyframe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Baseline profile 66, constraint_set1 (0xc0), level 3.1 (31).
    const SPS: &[u8] = &[0x67, 0x42, 0xc0, 0x1f, 0xda, 0x01];
    const PPS: &[u8] = &[0x68, 0xce, 0x3c, 0x80];
    const IDR: &[u8] = &[0x65, 0x88, 0x84, 0x00, 0x33];
    const P: &[u8] = &[0x41, 0x9a, 0x02];
    const AUD: &[u8] = &[0x09, 0xf0];

    fn stream(nals: &[&[u8]], short: bool) -> Vec<u8> {
        let mut v = Vec::new();
        for n in nals {
            v.extend_from_slice(if short { &[0, 0, 1] } else { &[0, 0, 0, 1] });
            v.extend_from_slice(n);
        }
        v
    }

    #[test]
    fn parses_three_and_four_byte_start_codes() {
        for short in [false, true] {
            let s = stream(&[SPS, PPS, IDR], short);
            assert_eq!(nal_units(&s), vec![SPS, PPS, IDR]);
        }
        let mixed = [&[0, 0, 0, 1][..], SPS, &[0, 0, 1], P].concat();
        assert_eq!(nal_units(&mixed), vec![SPS, P]);
        assert!(nal_units(&[1, 2, 3]).is_empty());
        assert!(nal_units(&[]).is_empty());
    }

    #[test]
    fn detects_idr() {
        assert!(is_idr(&stream(&[SPS, PPS, IDR], false)));
        assert!(!is_idr(&stream(&[P], false)));
        assert!(!is_idr(&stream(&[SPS, PPS], false)));
    }

    #[test]
    fn codec_string_from_sps() {
        assert_eq!(
            avc1_codec_string(&stream(&[SPS, PPS, IDR], false)).as_deref(),
            Some("avc1.42c01f")
        );
        let main = [0x67, 0x4d, 0x40, 0x28, 0x00];
        assert_eq!(
            avc1_codec_string(&stream(&[&main], true)).as_deref(),
            Some("avc1.4d4028")
        );
        assert_eq!(avc1_codec_string(&stream(&[P], false)), None);
        assert_eq!(
            avc1_codec_string(&stream(&[&[0x67, 0x42]], false)),
            None,
            "truncated SPS"
        );
    }

    #[test]
    fn keyframes_get_parameter_sets_first() {
        let mut n = Normalizer::new();
        // AUD first, parameter sets in the wrong order: fixed up.
        let (out, key) = n.normalize(&stream(&[AUD, PPS, SPS, IDR], true));
        assert!(key);
        assert_eq!(out, stream(&[SPS, PPS, IDR], false));
        // A later IDR without in-band parameter sets gets the cached ones.
        let (out, key) = n.normalize(&stream(&[AUD, IDR], false));
        assert!(key);
        assert_eq!(out, stream(&[SPS, PPS, IDR], false));
        // Delta frames pass through without parameter sets.
        let (out, key) = n.normalize(&stream(&[AUD, P], false));
        assert!(!key);
        assert_eq!(out, stream(&[P], false));
    }

    #[test]
    fn seeded_parameter_sets_are_used() {
        let mut n = Normalizer::new();
        n.seed(&stream(&[SPS, PPS], true));
        let (out, key) = n.normalize(&stream(&[IDR], false));
        assert!(key);
        assert_eq!(out, stream(&[SPS, PPS, IDR], false));
    }

    #[test]
    fn sei_is_kept_and_order_preserved() {
        let sei: &[u8] = &[0x06, 0x05, 0x01, 0x80];
        let mut n = Normalizer::new();
        let (out, _) = n.normalize(&stream(&[SPS, PPS, sei, IDR], false));
        assert_eq!(out, stream(&[SPS, PPS, sei, IDR], false));
    }
}
