use anyhow::{Context, anyhow, bail};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use redb::{ConcurrencyMode, Database, ReadableDatabase, ReadableTable, TableDefinition};
use sha2::{Digest, Sha256};

use crate::Error;
use crate::decision::api::{Model, Probability, Question};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheFile(PathBuf);

impl CacheFile {
    pub fn try_new(value: impl AsRef<OsStr>) -> Result<CacheFile, Error> {
        let value = value.as_ref();
        if value.is_empty() {
            bail!("the cache file is empty");
        }
        Ok(CacheFile(PathBuf::from(value)))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

/// Each noul's probability, under its [`CacheKey`].
const ANSWERS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("noul_probabilities");
#[derive(Clone)]
pub struct Cache {
    db: Arc<Database>,
    writer: Arc<Mutex<Option<Writer>>>,
}

struct Writer {
    queue: Sender<Entry>,
    thread: JoinHandle<Result<(), Error>>,
}

struct Entry {
    key: CacheKey,
    probability: Vec<u8>,
}

/// One noul asked of jev: the URL, the model, the state and the question, without its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheKey([u8; 32]);

impl CacheKey {
    pub(crate) fn new(url: &url::Url, model: &Model, state: &str, question: &Question) -> CacheKey {
        let question = serde_json::to_string(question).expect("a question serializes");
        let mut hasher = Sha256::new();
        for field in [url.as_str(), model.as_str(), state, question.as_str()] {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field);
        }
        CacheKey(hasher.finalize().into())
    }
}

impl Cache {
    pub fn open(file: &CacheFile) -> Result<Cache, Error> {
        let path = file.path();
        let open = || -> Result<Cache, Error> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            Cache::over(Arc::new(database(path)?))
        };
        open().with_context(|| format!("{}", path.display()))
    }

    /// The cache kept in `db`, a database opened with [`database`], which may hold other tables.
    pub(crate) fn over(db: Arc<Database>) -> Result<Cache, Error> {
        match db.begin_read()?.open_table(ANSWERS) {
            Ok(_) | Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(e) => return Err(e.into()),
        }
        let (queue, received) = std::sync::mpsc::channel();
        let thread = {
            let db = Arc::clone(&db);
            std::thread::spawn(move || write(&db, &received))
        };
        Ok(Cache {
            db,
            writer: Arc::new(Mutex::new(Some(Writer { queue, thread }))),
        })
    }

    /// The probability cached under each of `keys`, in their order, read in one transaction.
    pub(crate) async fn get(&self, keys: Vec<CacheKey>) -> Result<Vec<Option<Probability>>, Error> {
        let db = Arc::clone(&self.db);
        let stored = tokio::task::spawn_blocking(move || -> Result<Vec<Option<Vec<u8>>>, Error> {
            let read = db.begin_read()?;
            let table = match read.open_table(ANSWERS) {
                Ok(table) => table,
                Err(redb::TableError::TableDoesNotExist(_)) => return Ok(vec![None; keys.len()]),
                Err(e) => return Err(e.into()),
            };
            keys.iter()
                .map(|key| {
                    Ok(table
                        .get(key.0.as_slice())?
                        .map(|probability| probability.value().to_vec()))
                })
                .collect()
        })
        .await
        .context("the cache read")?
        .context("the cache read")?;
        stored
            .into_iter()
            .map(|stored| {
                stored
                    .map(|stored| postcard::from_bytes::<Probability>(&stored))
                    .transpose()
                    .context("the cache read: a cached answer does not decode")
            })
            .collect()
    }

    /// Fails once the writer has stopped after a failed write; [`Cache::finish`] returns that
    /// write's error.
    pub(crate) fn put(&self, key: CacheKey, probability: Probability) -> Result<(), Error> {
        let entry = Entry {
            key,
            probability: postcard::to_stdvec(&probability).context("the cache write")?,
        };
        let writer = self
            .writer
            .lock()
            .map_err(|_| anyhow!("the cache writer lock is poisoned"))?;
        let Some(writer) = writer.as_ref() else {
            bail!("the cache write: the cache is finished");
        };
        writer.queue.send(entry).map_err(|_| {
            anyhow!("the cache write: the writer stopped; finishing the cache gives why")
        })
    }

    pub fn finish(&self) -> Result<(), Error> {
        let writer = self
            .writer
            .lock()
            .expect("the cache writer lock is not poisoned")
            .take();
        let Some(Writer { queue, thread }) = writer else {
            return Ok(());
        };
        drop(queue);
        thread
            .join()
            .map_err(|_| anyhow!("the cache writer panicked"))?
            .context("the cache write")
    }
}

pub(crate) fn database(path: &Path) -> Result<Database, redb::DatabaseError> {
    let mut builder = Database::builder();
    builder.set_concurrency_mode(ConcurrencyMode::MultiWriter);
    builder.create(path)
}

fn write(db: &Database, received: &Receiver<Entry>) -> Result<(), Error> {
    while let Ok(first) = received.recv() {
        let batch: Vec<Entry> = std::iter::once(first).chain(received.try_iter()).collect();
        let transaction = db.begin_write()?;
        {
            let mut table = transaction.open_table(ANSWERS)?;
            for entry in &batch {
                table.insert(entry.key.0.as_slice(), entry.probability.as_slice())?;
            }
        }
        transaction.commit()?;
    }
    Ok(())
}
