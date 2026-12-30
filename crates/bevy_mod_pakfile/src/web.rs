//! Reads the files of a game directory from the web server that the page came from.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use bevy_asset::io::{
    AssetReader, AssetReaderError, ErasedAssetReader, PathStream, Reader, VecReader,
    wasm::HttpWasmAssetReader,
};
use bevy_log as log;
use hashbrown::HashMap;
use tokio::sync::OnceCell;

/// Files up to this size are kept, as e.g. the palette is read again for every texture.
const KEPT: usize = 1024 * 1024;

/// How often a file is asked for before giving up. A browser refuses requests if there are too
/// many at once.
const TRIES: usize = 3;

/// A file, once it is there. `None` if the server doesn't have it.
type File = Arc<OnceCell<Option<Arc<Vec<u8>>>>>;

/// Asks for each file only once, however many assets are made of it at the same time.
pub(crate) struct WebReader {
    http: HttpWasmAssetReader,
    files: Mutex<HashMap<PathBuf, File>>,
}

impl WebReader {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { http: HttpWasmAssetReader::new(root), files: Mutex::default() }
    }

    fn files(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, File>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn ask(&self, path: &Path) -> Result<Option<Arc<Vec<u8>>>, AssetReaderError> {
        let mut tries = 1;
        loop {
            let mut bytes = Vec::new();
            let asked = async {
                let mut reader = ErasedAssetReader::read(&self.http, path).await?;
                reader.read_to_end(&mut bytes).await?;
                Ok(())
            };
            match asked.await {
                Ok(()) => return Ok(Some(Arc::new(bytes))),
                Err(AssetReaderError::NotFound(_)) => return Ok(None),
                Err(e) if tries >= TRIES => {
                    log::warn!("Could not load {}: {e}", path.display());
                    return Err(e);
                }
                Err(_) => tries += 1,
            }
        }
    }
}

impl AssetReader for WebReader {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        let file = self.files().entry(path.to_owned()).or_default().clone();
        let bytes = file.get_or_try_init(|| self.ask(path)).await?.clone();
        let bytes = bytes.ok_or_else(|| AssetReaderError::NotFound(path.to_owned()))?;
        if bytes.len() > KEPT {
            self.files().remove(path);
            drop(file);
        }
        Ok(VecReader::new(Arc::unwrap_or_clone(bytes)))
    }

    async fn read_meta<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        ErasedAssetReader::read_meta(&self.http, path).await
    }

    async fn read_directory<'a>(
        &'a self,
        path: &'a Path,
    ) -> Result<Box<PathStream>, AssetReaderError> {
        ErasedAssetReader::read_directory(&self.http, path).await
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        ErasedAssetReader::is_directory(&self.http, path).await
    }
}
