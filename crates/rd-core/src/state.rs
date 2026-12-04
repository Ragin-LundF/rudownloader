use url::Url;

/// Per-download resume data, written in batches by the engine.
#[derive(Debug, Clone, PartialEq)]
pub enum DownloadState {
    Http(HttpState),
    Segments(SegmentState),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HttpState {
    pub final_url: Option<Url>,
    pub size: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub chunks: Vec<Chunk>,
}

/// Byte range `start..end` of the part file; `done` bytes from `start` are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub start: u64,
    pub end: u64,
    pub done: u64,
}

/// HLS/DASH resume data; playlist and variant live in the item's `Transfer`.
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentState {
    pub done: SegmentBitmap,
}

/// One bit per segment, set when the segment is downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentBitmap {
    len: usize,
    bits: Vec<u8>,
}

impl SegmentBitmap {
    pub fn new(len: usize) -> Self {
        Self {
            len,
            bits: vec![0; len.div_ceil(8)],
        }
    }

    /// Rebuilds a bitmap from stored bytes; `None` if the byte count does not fit `len`.
    pub fn from_bytes(len: usize, bits: Vec<u8>) -> Option<Self> {
        (bits.len() == len.div_ceil(8)).then_some(Self { len, bits })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bits
    }

    /// Marks `segment` as done; returns `false` and changes nothing if it is out of range.
    pub fn set(&mut self, segment: usize) -> bool {
        if segment >= self.len {
            return false;
        }
        self.bits[segment / 8] |= 1 << (segment % 8);
        true
    }

    pub fn is_set(&self, segment: usize) -> bool {
        segment < self.len && self.bits[segment / 8] & (1 << (segment % 8)) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_ignores_segments_out_of_range() {
        let mut bitmap = SegmentBitmap::new(9);

        assert!(bitmap.set(8));
        assert!(!bitmap.set(9));
        assert!(!bitmap.set(usize::MAX));
        assert_eq!(bitmap.as_bytes(), [0, 1]);
    }
}
