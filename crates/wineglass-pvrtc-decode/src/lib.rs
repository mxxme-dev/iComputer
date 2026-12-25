//! Validated, bounded PVRTC1 decompression to tightly packed RGBA8.
//! Uses the MIT-licensed PowerVR SDK reference decoder in vendor/.
extern "C" {
    fn wineglass_pvrtc_decode(
        data: *const u32,
        two_bit: u32,
        width: u32,
        height: u32,
        output: *mut u8,
    ) -> u32;
}

pub fn input_size(width: u32, height: u32, two_bit: bool) -> Option<usize> {
    if !(1..=4096).contains(&width)
        || !(1..=4096).contains(&height)
        || !width.is_power_of_two()
        || !height.is_power_of_two()
    {
        return None;
    }
    Some(
        width.max(if two_bit { 16 } else { 8 }) as usize * height.max(8) as usize
            / if two_bit { 4 } else { 2 },
    )
}

pub fn decode_rgba(
    data: &[u8],
    width: u32,
    height: u32,
    two_bit: bool,
    alpha: bool,
) -> Option<Vec<u8>> {
    let size = input_size(width, height, two_bit)?;
    if data.len() != size {
        return None;
    }
    // The upstream decoder accesses 32-bit words. Copy into aligned, native
    // word storage; PVRTC is little-endian, as are our supported hosts.
    let words: Vec<u32> = data
        .chunks_exact(4)
        .map(|p| u32::from_le_bytes(p.try_into().unwrap()))
        .collect();
    let mut rgba = vec![0; width as usize * height as usize * 4];
    // SAFETY: checked power-of-two dimensions, valid padded input byte count,
    // aligned input words, and a complete output buffer. The wrapper catches
    // C++ allocation exceptions rather than letting them cross the ABI.
    let n = unsafe {
        wineglass_pvrtc_decode(
            words.as_ptr(),
            u32::from(two_bit),
            width,
            height,
            rgba.as_mut_ptr(),
        )
    };
    if n as usize != size {
        return None;
    }
    if !alpha {
        for p in rgba.chunks_exact_mut(4) {
            p[3] = 255;
        }
    }
    Some(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opaque_red_reference_blocks_and_minimum_dimensions() {
        // Both endpoints opaque RGB red; zero modulation, four identical words.
        let block = [0, 0, 0, 0, 0, 0xfc, 0, 0xfc];
        let input = block.repeat(4);
        for (w, h, two) in [(8, 8, false), (4, 4, false), (16, 8, true), (4, 4, true)] {
            let pixels = decode_rgba(&input, w, h, two, true).unwrap();
            assert_eq!(pixels.len(), w as usize * h as usize * 4);
            assert!(pixels.chunks_exact(4).all(|p| p == [255, 0, 0, 255]));
        }
        assert!(decode_rgba(&input[..31], 8, 8, false, true).is_none());
        assert!(input_size(7, 8, false).is_none());
        assert!(input_size(8192, 8, false).is_none());
    }
}
