//! Node ids of the ways that relations need, kept on disk between pass 2 and pass 3.
//!
//! Pass 2 appends each member way's node ids to a temporary file (8 bytes per id) and indexes it
//! by way id; pass 3 memory-maps the file and resolves the ids through the node store. On the
//! planet this is tens of millions of ways, too many to keep as coordinates on the heap.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use memmap2::Mmap;

/// Member ways collected by one block, appended to the store in one go.
#[derive(Debug, Default)]
pub struct MemberBuf {
    ways: Vec<(i64, u32)>,
    refs: Vec<i64>,
}

impl MemberBuf {
    pub fn push(&mut self, id: i64, refs: &[i64]) {
        self.ways
            .push((id, u32::try_from(refs.len()).expect("way below 2^32 nodes")));
        self.refs.extend_from_slice(refs);
    }
}

/// Collects member ways from many threads.
#[derive(Debug)]
pub struct MemberWaysWriter {
    path: PathBuf,
    inner: Mutex<WriterInner>,
}

#[derive(Debug)]
struct WriterInner {
    file: BufWriter<File>,
    /// Ids written so far.
    len: u64,
    /// Way id → (offset in ids, number of ids).
    index: HashMap<i64, (u64, u32)>,
}

impl MemberWaysWriter {
    /// Creates `member-ways.bin` in `dir`.
    ///
    /// # Errors
    /// When the file cannot be created.
    pub fn create(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("member-ways.bin");
        // Readable too: `finish` maps the same handle.
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        let file = BufWriter::with_capacity(1 << 20, file);
        Ok(Self {
            path,
            inner: Mutex::new(WriterInner {
                file,
                len: 0,
                index: HashMap::new(),
            }),
        })
    }

    /// Appends a block's member ways.
    ///
    /// # Errors
    /// When writing fails.
    pub fn append(&self, buf: &MemberBuf) -> io::Result<()> {
        if buf.ways.is_empty() {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(buf.refs.len() * 8);
        for r in &buf.refs {
            bytes.extend_from_slice(&r.to_le_bytes());
        }
        let mut inner = self.inner.lock().expect("lock poisoned");
        inner.file.write_all(&bytes)?;
        let mut offset = inner.len;
        for &(id, n) in &buf.ways {
            inner.index.insert(id, (offset, n));
            offset += u64::from(n);
        }
        inner.len = offset;
        Ok(())
    }

    /// Finishes writing and maps the file for reading.
    ///
    /// # Errors
    /// When flushing or mapping fails.
    pub fn finish(self) -> io::Result<MemberWays> {
        let inner = self.inner.into_inner().expect("lock poisoned");
        let file = inner
            .file
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        let map = if inner.len == 0 {
            None
        } else {
            // SAFETY: the file is ours (a temporary file we just wrote) and nobody modifies it
            // while it is mapped.
            Some(unsafe { Mmap::map(&file)? })
        };
        Ok(MemberWays {
            path: self.path,
            map,
            index: inner.index,
        })
    }
}

/// Member ways by way id, memory-mapped. Deletes its file when dropped.
#[derive(Debug)]
pub struct MemberWays {
    path: PathBuf,
    map: Option<Mmap>,
    index: HashMap<i64, (u64, u32)>,
}

impl MemberWays {
    #[must_use]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Node ids of way `id`, in order.
    #[must_use]
    pub fn get(&self, id: i64) -> Option<impl ExactSizeIterator<Item = i64> + '_> {
        let &(offset, n) = self.index.get(&id)?;
        let start = usize::try_from(offset).ok()? * 8;
        let bytes = self.map.as_ref()?.get(start..start + n as usize * 8)?;
        Some(
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|b| i64::from_le_bytes(*b)),
        )
    }
}

impl Drop for MemberWays {
    fn drop(&mut self) {
        self.map = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_member_ways() {
        let dir = std::env::temp_dir().join(format!("rustile-members-{}", std::process::id()));
        let writer = MemberWaysWriter::create(&dir).unwrap();
        let mut a = MemberBuf::default();
        a.push(10, &[1, 2, 3]);
        a.push(11, &[]);
        let mut b = MemberBuf::default();
        b.push(-7, &[i64::MAX, i64::MIN]);
        writer.append(&a).unwrap();
        writer.append(&MemberBuf::default()).unwrap();
        writer.append(&b).unwrap();
        let ways = writer.finish().unwrap();
        assert_eq!(ways.len(), 3);
        assert_eq!(ways.get(10).unwrap().collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(ways.get(11).unwrap().count(), 0);
        assert_eq!(
            ways.get(-7).unwrap().collect::<Vec<_>>(),
            [i64::MAX, i64::MIN]
        );
        assert!(ways.get(12).is_none());
        drop(ways);
        assert!(!dir.join("member-ways.bin").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
