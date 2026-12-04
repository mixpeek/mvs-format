//! Multi-vector fields are outside this crate; `meta.json` still names their section offsets.

/// Byte ranges of one multi-vector object's sections, as `meta.json` records them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sections {
    pub dir: (u64, u64, u64),
    pub tok8: (u64, u64, u64),
    pub tok32: (u64, u64, u64),
    pub docs: u64,
    pub tokens: u64,
    pub floats: u64,
}
