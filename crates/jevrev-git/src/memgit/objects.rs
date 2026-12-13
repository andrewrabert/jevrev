use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use gix::odb::pack;

use super::Pack;
use crate::error::Error;

pub(crate) const OBJECT_HASH: gix::hash::Kind = gix::hash::Kind::Sha1;

pub struct Objects {
    pack: Pack,
    data: pack::data::File<Arc<[u8]>>,
    index: pack::index::File<Vec<u8>>,
    inflate: Mutex<gix::zlib::Inflate>,
}

impl std::fmt::Debug for Objects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Objects")
            .field("bytes", &self.pack.as_bytes().len())
            .field("objects", &self.index.num_objects())
            .finish_non_exhaustive()
    }
}

fn entry_bytes(range: pack::data::EntryRange, pack: &Arc<[u8]>) -> Option<&[u8]> {
    pack.get(usize::try_from(range.start).ok()?..usize::try_from(range.end).ok()?)
}

impl Objects {
    pub fn new(pack: Pack) -> Result<Objects, Error> {
        let bytes = pack.shared();
        let mut entries = pack::data::input::BytesToEntriesIter::new_from_header(
            &bytes[..],
            pack::data::input::Mode::Verify,
            pack::data::input::EntryDataMode::Crc32,
            OBJECT_HASH,
        )
        .map_err(Error::git)?;
        let pack_version = entries.version();
        let mut index = Vec::new();
        pack::index::write_data_iter_to_stream(
            pack::index::Version::default(),
            || {
                Ok((
                    entry_bytes as fn(pack::data::EntryRange, &Arc<[u8]>) -> Option<&[u8]>,
                    bytes.clone(),
                ))
            },
            &mut entries,
            Some(1),
            &mut gix::progress::Discard,
            &mut index,
            &AtomicBool::new(false),
            OBJECT_HASH,
            None,
            pack_version,
        )
        .map_err(Error::git)?;
        let index = pack::index::File::from_data(index, PathBuf::from("memory.idx"), OBJECT_HASH)
            .map_err(Error::git)?;
        let data = pack::data::File::from_data(bytes, PathBuf::from("memory.pack"), OBJECT_HASH)
            .map_err(Error::git)?;
        Ok(Objects {
            pack,
            data,
            index,
            inflate: Mutex::new(gix::zlib::Inflate::default()),
        })
    }

    pub fn pack(&self) -> &Pack {
        &self.pack
    }
}

impl gix::objs::Find for Objects {
    fn try_find<'a>(
        &self,
        id: &gix::hash::oid,
        buffer: &'a mut Vec<u8>,
    ) -> gix::Result<Option<gix::objs::Data<'a>>> {
        let Some(idx) = self.index.lookup(id) else {
            return Ok(None);
        };
        let entry = self.data.entry(self.index.pack_offset_at_index(idx))?;
        let mut inflate = self
            .inflate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = self.data.decode_entry(
            entry,
            buffer,
            &mut inflate,
            &|base, _| {
                self.index
                    .lookup(base)
                    .map(|idx| {
                        self.data
                            .entry(self.index.pack_offset_at_index(idx))
                            .map(pack::data::decode::entry::ResolvedBase::InPack)
                    })
                    .transpose()
            },
            &mut pack::cache::Never,
        )?;
        Ok(Some(gix::objs::Data::new(
            buffer,
            decoded.kind,
            OBJECT_HASH,
        )))
    }
}

impl gix::objs::FindHeader for Objects {
    fn try_header(&self, id: &gix::hash::oid) -> gix::Result<Option<gix::objs::Header>> {
        let mut buffer = Vec::new();
        Ok(
            gix::objs::Find::try_find(self, id, &mut buffer)?.map(|data| gix::objs::Header {
                kind: data.kind,
                size: data.data.len() as u64,
            }),
        )
    }
}
