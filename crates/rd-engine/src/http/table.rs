use rd_core::Chunk;

/// Smallest half a chunk is split into when a connection runs idle.
const MIN_STEAL: u64 = 1024 * 1024;

/// Chunk table of one download plus what each chunk has taken from the network. `received` counts
/// bytes buffered or written; `Chunk::done` only bytes written to the part file.
pub(super) struct ChunkTable {
    chunks: Vec<Chunk>,
    received: Vec<u64>,
    active: Vec<bool>,
}

impl ChunkTable {
    pub fn new(chunks: Vec<Chunk>) -> Self {
        Self {
            received: chunks.iter().map(|chunk| chunk.done).collect(),
            active: vec![false; chunks.len()],
            chunks,
        }
    }

    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    /// Hands out an idle unfinished chunk, else splits off the second half of the largest
    /// unreceived rest (work stealing); `None` when nothing is worth splitting.
    pub fn next_chunk(&mut self) -> Option<usize> {
        let idle = (0..self.chunks.len()).find(|&i| !self.active[i] && self.remaining(i) > 0);
        if let Some(i) = idle {
            self.active[i] = true;
            return Some(i);
        }
        let victim = (0..self.chunks.len()).max_by_key(|&i| self.remaining(i))?;
        let half = self.remaining(victim) / 2;
        if half < MIN_STEAL {
            return None;
        }
        let end = self.chunks[victim].end;
        self.chunks[victim].end = end - half;
        self.chunks.push(Chunk {
            start: end - half,
            end,
            done: 0,
        });
        self.received.push(0);
        self.active.push(true);
        Some(self.chunks.len() - 1)
    }

    pub fn next_byte(&self, i: usize) -> u64 {
        self.chunks[i].start + self.received[i]
    }

    pub fn end(&self, i: usize) -> u64 {
        self.chunks[i].end
    }

    pub fn is_complete(&self, i: usize) -> bool {
        self.remaining(i) == 0
    }

    /// Takes up to `len` arriving bytes for chunk `i` and returns how many fit before its end,
    /// which may have moved since the request was sent.
    pub fn accept(&mut self, i: usize, len: usize) -> usize {
        let taken = self.remaining(i).min(len as u64);
        self.received[i] += taken;
        taken as usize
    }

    /// Ends an open-ended chunk (unknown size) at what was received.
    pub fn close(&mut self, i: usize) {
        self.chunks[i].end = self.next_byte(i);
    }

    pub fn write_offset(&self, i: usize) -> u64 {
        self.chunks[i].start + self.chunks[i].done
    }

    pub fn mark_written(&mut self, i: usize, len: u64) {
        self.chunks[i].done += len;
    }

    /// Forgets all progress of chunk `i`, for servers that cannot resume.
    pub fn restart(&mut self, i: usize) {
        self.chunks[i].done = 0;
        self.received[i] = 0;
    }

    fn remaining(&self, i: usize) -> u64 {
        self.chunks[i].end - self.next_byte(i)
    }
}

/// A stored table is usable only when its chunks cover `0..size` without gaps or overlaps and no
/// chunk claims more bytes than it spans.
pub(super) fn covers(chunks: &[Chunk], size: u64) -> bool {
    let mut sorted = chunks.to_vec();
    sorted.sort_by_key(|chunk| chunk.start);
    let mut next = 0;
    for chunk in &sorted {
        if chunk.start != next || chunk.end < chunk.start || chunk.done > chunk.end - chunk.start {
            return false;
        }
        next = chunk.end;
    }
    next == size
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn idle_connection_splits_the_unreceived_rest_of_the_largest_chunk() {
        let mut table = ChunkTable::new(vec![
            Chunk {
                start: 0,
                end: 4 * MIB,
                done: 0,
            },
            Chunk {
                start: 4 * MIB,
                end: 12 * MIB,
                done: 0,
            },
        ]);
        assert_eq!(table.next_chunk(), Some(0));
        assert_eq!(table.next_chunk(), Some(1));
        table.accept(1, 2 * MIB as usize);

        assert_eq!(table.next_chunk(), Some(2));

        assert_eq!(table.end(1), 9 * MIB);
        assert_eq!(table.next_byte(2), 9 * MIB);
        assert_eq!(table.end(2), 12 * MIB);
        assert_eq!(table.accept(1, 5 * MIB as usize), 3 * MIB as usize);
        assert!(table.is_complete(1));
    }

    #[test]
    fn covers_rejects_gaps_overlaps_and_overfull_chunks() {
        let chunk = |start, end, done| Chunk { start, end, done };

        assert!(covers(&[chunk(5, 10, 5), chunk(0, 5, 0)], 10));
        assert!(!covers(&[chunk(0, 4, 0), chunk(5, 10, 0)], 10));
        assert!(!covers(&[chunk(0, 6, 0), chunk(5, 10, 0)], 10));
        assert!(!covers(&[chunk(0, 5, 6), chunk(5, 10, 0)], 10));
        assert!(!covers(&[chunk(0, 5, 0), chunk(5, 4, 0)], 10));
        assert!(!covers(&[chunk(0, 5, 0)], 10));
    }

    #[test]
    fn small_rests_are_not_split() {
        let mut table = ChunkTable::new(vec![Chunk {
            start: 0,
            end: 2 * MIB + 1,
            done: 0,
        }]);
        assert_eq!(table.next_chunk(), Some(0));
        table.accept(0, 2);

        assert_eq!(table.next_chunk(), None);
    }
}
