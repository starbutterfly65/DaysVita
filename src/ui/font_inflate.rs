//! Bounded inflation for the immutable embedded font.
//!
//! Never format miniz's DecompressError with Debug: its output field owns the
//! entire partial font, and formatting those bytes can exhaust Vita's heap.

/// Decoded size of assets/daysengine-font.dat.zlib. Update with the asset.
pub(crate) const FONT_BYTES: usize = 43_873_690;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("font allocation of {bytes} bytes failed: {source}")]
    Allocation {
        bytes: usize,
        source: std::collections::TryReserveError,
    },
    #[cfg(not(target_os = "vita"))]
    #[error("embedded font inflate status={0:?}")]
    Inflate(miniz_oxide::inflate::TINFLStatus),
    #[cfg(target_os = "vita")]
    #[error("embedded font zlib error {0}")]
    Zlib(std::ffi::c_int),
    #[error("embedded font size mismatch: expected {expected}, decoded {actual}")]
    Size { expected: usize, actual: usize },
}

pub(crate) fn inflate(input: &[u8], expected: usize) -> Result<Vec<u8>, Error> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(expected)
        .map_err(|source| Error::Allocation {
            bytes: expected,
            source,
        })?;
    output.resize(expected, 0);
    let actual = inflate_into(input, &mut output)?;
    if actual != expected {
        return Err(Error::Size { expected, actual });
    }
    Ok(output)
}

#[cfg(not(target_os = "vita"))]
fn inflate_into(input: &[u8], output: &mut [u8]) -> Result<usize, Error> {
    miniz_oxide::inflate::decompress_slice_iter_to_slice(
        output,
        std::iter::once(input),
        true,
        false,
    )
    .map_err(Error::Inflate)
}

#[cfg(target_os = "vita")]
#[allow(unsafe_code)]
fn inflate_into(input: &[u8], output: &mut [u8]) -> Result<usize, Error> {
    use std::ffi::{c_int, c_ulong};

    unsafe extern "C" {
        fn uncompress(
            dest: *mut u8,
            dest_len: *mut c_ulong,
            source: *const u8,
            source_len: c_ulong,
        ) -> c_int;
    }

    // VitaSDK zlib uses 32-bit unsigned long, the same width as Vita's usize.
    let mut written = output.len() as c_ulong;
    // SAFETY: Both buffers are valid for their declared sizes and do not overlap.
    // zlib checks the stream checksum and respects the output capacity.
    let status = unsafe {
        uncompress(
            output.as_mut_ptr(),
            &mut written,
            input.as_ptr(),
            input.len() as c_ulong,
        )
    };
    if status != 0 {
        return Err(Error::Zlib(status));
    }
    Ok(written as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_font_inflates_to_the_declared_size_with_checksum_validation() {
        let input = include_bytes!("../../assets/daysengine-font.dat.zlib");
        let output = inflate(input, FONT_BYTES).unwrap();
        assert_eq!(output.len(), FONT_BYTES);
        assert_eq!(output.capacity(), FONT_BYTES);
        // Compare against the previous decoder on the host, byte for byte.
        assert_eq!(
            output,
            miniz_oxide::inflate::decompress_to_vec_zlib(input).unwrap()
        );
    }

    #[test]
    fn invalid_streams_have_small_errors_without_partial_output() {
        let input = miniz_oxide::deflate::compress_to_vec_zlib(&vec![7; 8192], 6);
        let mut corrupt = input.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        for bad in [&corrupt[..], &input[..input.len() / 2]] {
            let error = inflate(bad, 8192).unwrap_err();
            assert!(format!("{error:?}").len() < 100);
            assert!(error.to_string().len() < 100);
        }
        assert!(inflate(&input, 32).is_err());
        assert!(matches!(
            inflate(&input, 8193),
            Err(Error::Size { actual: 8192, .. })
        ));
        assert!(matches!(
            inflate(&input, usize::MAX),
            Err(Error::Allocation { .. })
        ));
    }
}
