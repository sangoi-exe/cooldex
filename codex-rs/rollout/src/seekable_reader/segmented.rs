//! A frozen tail plus one lazy sealed cursor. Forward-only scans stream compressed
//! bytes; random access snapshots only the compressed part being addressed.

use std::fs::File;
use std::io;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;
use std::path::PathBuf;

use super::CancellableReader;
use super::RolloutReader;
use super::snapshot;
use crate::segments::Part;

pub(super) fn locate(anchor: &Path, head: &Part, offset: u64) -> io::Result<Part> {
    if offset >= head.byte_start {
        return Ok(head.clone());
    }
    let mut lower = Part::first();
    let mut upper = head.number;
    while offset > lower.byte_start && upper - lower.number > 1 {
        let middle = lower.number + (upper - lower.number) / 2;
        let part = head.at(anchor, middle)?;
        if part.byte_start <= offset {
            lower = part;
        } else {
            upper = middle;
        }
    }
    Ok(lower)
}

struct Sealed<R> {
    part: Part,
    next: Part,
    reader: R,
}

pub(super) struct Segmented<R, F> {
    anchor: PathBuf,
    head: Part,
    active: R,
    end: Option<u64>,
    sealed: Option<Sealed<R>>,
    offset: u64,
    reposition: bool,
    is_cancelled: F,
}

type Stream = Box<dyn Read + Send>;

impl Segmented<Stream, fn() -> bool> {
    pub(super) fn stream(anchor: PathBuf, head: Part, source: RolloutReader) -> io::Result<Self> {
        // A compressed representation is immutable; its exact decoded length need not be
        // discovered to read the first record. An appendable file needs a captured limit.
        let end = match &source {
            RolloutReader::Plain(file) => Some(logical_end(&head, file)?),
            RolloutReader::Compressed(_) => None,
        };
        Ok(Self {
            anchor,
            head,
            active: Stream::open(source, &|| false)?,
            end,
            sealed: None,
            offset: 0,
            reposition: false,
            is_cancelled: || false,
        })
    }
}

fn logical_end(head: &Part, file: &File) -> io::Result<u64> {
    head.byte_start
        .checked_add(file.metadata()?.len())
        .ok_or_else(|| io::Error::other("rollout byte offset overflow"))
}

impl<F: Fn() -> bool> Segmented<File, F> {
    pub(super) fn seekable(
        anchor: PathBuf,
        head: Part,
        source: RolloutReader,
        is_cancelled: F,
    ) -> io::Result<Self> {
        let active = snapshot(source, &is_cancelled)?;
        let end = logical_end(&head, &active)?;
        Ok(Self {
            anchor,
            head,
            active,
            end: Some(end),
            sealed: None,
            offset: 0,
            reposition: false,
            is_cancelled,
        })
    }
}

impl<F: Fn() -> bool> Seek for Segmented<File, F> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        if (self.is_cancelled)() {
            return Err(io::Error::other("rollout read cancelled"));
        }
        let offset = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.offset.checked_add_signed(delta),
            SeekFrom::End(delta) => self.end.and_then(|end| end.checked_add_signed(delta)),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid rollout offset"))?;
        self.reposition |= offset != self.offset;
        self.offset = offset;
        Ok(offset)
    }
}

trait Input: Read + Sized {
    fn open(source: RolloutReader, is_cancelled: &impl Fn() -> bool) -> io::Result<Self>;
    fn position_at(&mut self, offset: u64) -> io::Result<()>;
}

impl Input for File {
    fn open(source: RolloutReader, is_cancelled: &impl Fn() -> bool) -> io::Result<Self> {
        snapshot(source, is_cancelled)
    }

    fn position_at(&mut self, offset: u64) -> io::Result<()> {
        self.seek(SeekFrom::Start(offset)).map(|_| ())
    }
}

impl Input for Stream {
    fn open(source: RolloutReader, _: &impl Fn() -> bool) -> io::Result<Self> {
        match source {
            RolloutReader::Plain(file) => Ok(Box::new(file)),
            RolloutReader::Compressed(file) => {
                Ok(Box::new(zstd::stream::read::Decoder::new(file)?))
            }
        }
    }

    fn position_at(&mut self, offset: u64) -> io::Result<()> {
        debug_assert_eq!(offset, 0);
        Ok(())
    }
}

impl<R: Input, F: Fn() -> bool> Read for Segmented<R, F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if (self.is_cancelled)() {
            return Err(io::Error::other("rollout read cancelled"));
        }
        if buffer.is_empty() || self.end.is_some_and(|end| self.offset >= end) {
            return Ok(0);
        }
        let (reader, start, end) = if self.offset >= self.head.byte_start {
            (&mut self.active, self.head.byte_start, self.end)
        } else {
            if !self.sealed.as_ref().is_some_and(|cursor| {
                (cursor.part.byte_start..cursor.next.byte_start).contains(&self.offset)
            }) {
                let part = match &self.sealed {
                    Some(cursor) if cursor.next.byte_start == self.offset => cursor.next.clone(),
                    _ => locate(&self.anchor, &self.head, self.offset)?,
                };
                let next = self.head.at(&self.anchor, part.number + 1)?;
                if next.byte_start <= self.offset {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "inconsistent rollout part boundary",
                    ));
                }
                self.sealed = None;
                let source = RolloutReader::open(&part.path(&self.anchor))?;
                self.sealed = Some(Sealed {
                    part,
                    next,
                    reader: R::open(source, &self.is_cancelled)?,
                });
            }
            let cursor = self.sealed.as_mut().expect("opened sealed cursor");
            (
                &mut cursor.reader,
                cursor.part.byte_start,
                Some(cursor.next.byte_start),
            )
        };
        if self.reposition || self.offset == start {
            reader.position_at(self.offset - start)?;
            self.reposition = false;
        }
        let limit = end.map_or(buffer.len(), |end| {
            (end - self.offset).min(buffer.len() as u64) as usize
        });
        let read = CancellableReader {
            inner: reader,
            is_cancelled: &self.is_cancelled,
        }
        .read(&mut buffer[..limit])?;
        if read == 0 && end.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "rollout part is shorter than its published range",
            ));
        }
        self.offset = self
            .offset
            .checked_add(read as u64)
            .ok_or_else(|| io::Error::other("rollout byte offset overflow"))?;
        Ok(read)
    }
}
