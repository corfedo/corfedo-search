//! Bounded external sorting for private inventory and module spool records.
use crate::{Cancellation, InventoryFile};
use anyhow::{Result, ensure};
use corfedo_model::Diagnostic;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::marker::PhantomData;
use std::{
    fs::File,
    io::{BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

const BATCH_BYTES: usize = 256 * 1024;
const MERGE_FAN_IN: usize = 16;

#[derive(Serialize, Deserialize)]
pub(crate) enum Record {
    File(InventoryFile),
    Diagnostic(Diagnostic),
}
pub(crate) trait SortRecord: Serialize + DeserializeOwned {
    fn key(&self) -> (&str, &str);
}

impl SortRecord for Record {
    fn key(&self) -> (&str, &str) {
        match self {
            Self::File(f) => (f.path.as_str(), ""),
            // A diagnostic without a path sorts first, ordered by its message.
            Self::Diagnostic(d) => match &d.path {
                Some(path) => (path.as_str(), ""),
                None => ("", d.message.as_str()),
            },
        }
    }
}

pub(crate) struct Records<R = Record> {
    _record: PhantomData<R>,
    reader: BufReader<File>,
    line: String,
}

impl<R: SortRecord> Records<R> {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            _record: PhantomData,
            reader: BufReader::new(File::open(path)?),
            line: String::new(),
        })
    }
}

impl<R: SortRecord> Iterator for Records<R> {
    type Item = Result<R>;
    fn next(&mut self) -> Option<Self::Item> {
        self.line.clear();
        match self.reader.read_line(&mut self.line) {
            Ok(0) => None,
            Ok(_) => Some(serde_json::from_str(&self.line).map_err(Into::into)),
            Err(e) => Some(Err(e.into())),
        }
    }
}

fn write_record<R: SortRecord>(writer: &mut BufWriter<File>, record: &R) -> Result<()> {
    serde_json::to_writer(&mut *writer, record)?;
    writer.write_all(b"\n")?;
    Ok(())
}

pub(crate) struct Sorter<R = Record> {
    directory: tempfile::TempDir,
    batch: Vec<R>,
    bytes: usize,
    runs: usize,
}

impl<R: SortRecord> Sorter<R> {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            directory: tempfile::tempdir()?,
            batch: vec![],
            bytes: 0,
            runs: 0,
        })
    }

    fn path(&self, pass: usize, run: usize) -> PathBuf {
        self.directory.path().join(format!("{pass}-{run}.jsonl"))
    }

    pub(crate) fn push(&mut self, record: R, cancel: &Cancellation) -> Result<()> {
        // Include vector capacity and owned strings in the batch estimate. One
        // bounded path record may exceed the target before the batch is flushed.
        self.bytes += 2 * (size_of::<R>() + serde_json::to_vec(&record)?.len());
        self.batch.push(record);
        if self.bytes >= BATCH_BYTES {
            self.flush(cancel)?;
        }
        Ok(())
    }

    fn flush(&mut self, cancel: &Cancellation) -> Result<()> {
        cancel.check()?;
        self.batch.sort_unstable_by(|a, b| a.key().cmp(&b.key()));
        let mut writer = BufWriter::new(File::create(self.path(0, self.runs))?);
        for record in self.batch.drain(..) {
            cancel.check()?;
            write_record(&mut writer, &record)?;
        }
        writer.flush()?;
        self.runs += 1;
        self.bytes = 0;
        Ok(())
    }

    pub(crate) fn finish(mut self, cancel: &Cancellation) -> Result<Sorted<R>> {
        if !self.batch.is_empty() || self.runs == 0 {
            self.flush(cancel)?;
        }
        let mut pass = 0;
        let mut runs = self.runs;
        while runs > 1 {
            let mut next_runs = 0;
            for start in (0..runs).step_by(MERGE_FAN_IN) {
                cancel.check()?;
                let end = (start + MERGE_FAN_IN).min(runs);
                let mut sources = (start..end)
                    .map(|r| Records::<R>::open(&self.path(pass, r)))
                    .collect::<Result<Vec<_>>>()?;
                let mut heads = sources
                    .iter_mut()
                    .map(|s| s.next().transpose())
                    .collect::<Result<Vec<_>>>()?;
                let mut writer = BufWriter::new(File::create(self.path(pass + 1, next_runs))?);
                loop {
                    cancel.check()?;
                    let smallest = heads
                        .iter()
                        .enumerate()
                        .filter_map(|(i, r)| r.as_ref().map(|r| (i, r.key())))
                        .min_by(|a, b| a.1.cmp(&b.1))
                        .map(|(i, _)| i);
                    let Some(i) = smallest else {
                        break;
                    };
                    write_record(&mut writer, &heads[i].take().expect("selected head"))?;
                    heads[i] = sources[i].next().transpose()?;
                }
                writer.flush()?;
                drop(sources);
                for run in start..end {
                    std::fs::remove_file(self.path(pass, run))?;
                }
                next_runs += 1;
            }
            runs = next_runs;
            pass += 1;
        }
        ensure!(runs == 1, "inventory sort output");
        let path = self.path(pass, 0);
        Ok(Sorted {
            _record: PhantomData,
            _directory: self.directory,
            path,
            merge_passes: pass,
        })
    }
}

pub(crate) struct Sorted<R = Record> {
    _record: PhantomData<R>,
    _directory: tempfile::TempDir,
    pub(crate) path: PathBuf,
    pub(crate) merge_passes: usize,
}

impl<R: SortRecord> Sorted<R> {
    pub(crate) fn records(&self) -> Result<Records<R>> {
        Records::open(&self.path)
    }
}
