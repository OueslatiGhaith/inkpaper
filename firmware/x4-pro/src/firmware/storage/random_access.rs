use defmt::warn;
use hadris_fat::r#async::{FatVolume, read::FileReader};
use hadris_io::{
    SeekFrom,
    r#async::{Read as HadrisRead, Seek as HadrisSeek},
};

use super::types::{RandomAccessHandle, StorageError};

pub(super) struct OpenRandomAccessFile<'a, D>
where
    D: HadrisRead + HadrisSeek<Error = <D as HadrisRead>::Error>,
{
    handle: RandomAccessHandle,
    reader: FileReader<'a, D>,
}

impl<'a, D> OpenRandomAccessFile<'a, D>
where
    D: HadrisRead + HadrisSeek<Error = <D as HadrisRead>::Error>,
{
    pub(super) async fn open(
        filesystem: &'a FatVolume<D>,
        path: &str,
        id: u32,
    ) -> Result<Self, StorageError> {
        let reader = filesystem.open_file_path(path).await.map_err(|error| {
            warn!(
                "random-access file open failed path={} error={:?}",
                path, error,
            );

            StorageError::Io
        })?;

        // Cache the FAT cluster chain once on open so random forward/backward
        // seeks (ZIP central directory, EPUB chapters/images, dictionaries)
        // index the chain in O(1) without re-walking the FAT from cluster 0.
        let reader = reader.with_cached_chain().await.map_err(|error| {
            warn!(
                "random-access cluster chain load failed path={} error={:?}",
                path, error,
            );

            StorageError::Io
        })?;

        let handle = RandomAccessHandle::new(id, reader.size() as u64);

        Ok(Self { handle, reader })
    }

    pub(super) const fn handle(&self) -> RandomAccessHandle {
        self.handle
    }

    pub(super) async fn read_exact_at(
        &mut self,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<(), StorageError> {
        let len_u64 = u64::try_from(buffer.len()).map_err(|_| StorageError::OutOfBounds)?;
        let end = offset
            .checked_add(len_u64)
            .ok_or(StorageError::OutOfBounds)?;

        if end > self.handle.len() {
            return Err(StorageError::OutOfBounds);
        }

        if buffer.is_empty() {
            return Ok(());
        }

        self.reader
            .seek(SeekFrom::Start(offset))
            .await
            .map_err(|error| {
                warn!("random-access seek failed error={:?}", error);
                StorageError::Io
            })?;

        let mut read = 0usize;
        while read < buffer.len() {
            let count = self.reader.read(&mut buffer[read..]).await.map_err(|error| {
                warn!("random-access read failed error={:?}", error);
                StorageError::Io
            })?;

            if count == 0 {
                return Err(StorageError::UnexpectedEof);
            }

            read += count;
        }

        Ok(())
    }
}
