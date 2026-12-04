//! Vector kernels: dot products and RaBitQ codes.

pub mod rabitq;
pub mod simd;

/// `n` bytes at `*pos`, advancing it, or an error naming `what` when the blob is short.
pub(crate) fn take<'a>(data: &'a [u8], pos: &mut usize, n: usize, what: &str) -> anyhow::Result<&'a [u8]> {
    let end = pos
        .checked_add(n)
        .ok_or_else(|| anyhow::anyhow!("{what}: length overflow (pos={} n={n})", *pos))?;
    anyhow::ensure!(end <= data.len(), "{what}: truncated (need {n} bytes at {}, len {})", *pos, data.len());
    let s = &data[*pos..end];
    *pos = end;
    Ok(s)
}
