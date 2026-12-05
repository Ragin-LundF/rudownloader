use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::PathBuf;

/// The volumes of a byte-split archive (`.7z.001`, `.zip.001`) read as one file.
pub(super) struct Joined {
    /// Each volume with the offset where it starts.
    volumes: Vec<(u64, File)>,
    len: u64,
    pos: u64,
}

impl Joined {
    pub(super) fn open(paths: &[PathBuf]) -> io::Result<BufReader<Self>> {
        let mut volumes = Vec::with_capacity(paths.len());
        let mut len = 0;
        for path in paths {
            let file = File::open(path)?;
            let size = file.metadata()?.len();
            volumes.push((len, file));
            len += size;
        }
        Ok(BufReader::new(Self {
            volumes,
            len,
            pos: 0,
        }))
    }
}

impl Read for Joined {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let index = self
            .volumes
            .partition_point(|(start, _)| *start <= self.pos);
        let Some((start, file)) = index.checked_sub(1).and_then(|i| self.volumes.get_mut(i)) else {
            return Ok(0);
        };
        file.seek(SeekFrom::Start(self.pos - *start))?;
        // The last volume starting at or before `pos` holds it, so empty volumes are skipped.
        let n = file.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Joined {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        self.pos = target
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before start"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_seeks_across_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = ["abc", "", "defg"]
            .iter()
            .enumerate()
            .map(|(i, content)| {
                let path = dir.path().join(format!("x.{i}"));
                std::fs::write(&path, content).unwrap();
                path
            })
            .collect();
        let mut joined = Joined::open(&paths).unwrap();
        let mut all = String::new();
        joined.read_to_string(&mut all).unwrap();
        assert_eq!(all, "abcdefg");

        joined.seek(SeekFrom::End(-5)).unwrap();
        let mut part = [0; 3];
        joined.read_exact(&mut part).unwrap();
        assert_eq!(&part, b"cde");
    }
}
